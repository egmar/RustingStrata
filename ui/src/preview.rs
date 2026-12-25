//! The artifact preview pane: a WinUI `WebView2` control driven through
//! reactor's `ElementRef::request_core_web_view2`, which hands us the
//! `ICoreWebView2` COM interface as an `IUnknown`. windows-reactor 0.101 does
//! not expose navigation methods on its `WebView2` declaration, so this module
//! defines the interface itself (vtable layout and IID copied from the WebView2
//! SDK bindings, `webview2-com-sys`) and calls `NavigateToString`.
//!
//! Everything here runs on the UI thread; the interface is initialized lazily
//! on the first `show()` and cached.
//!
//! Initialization is retryable: reactor completes a request with
//! `IntegrationError::Unavailable` when the element is not bound yet, was
//! destroyed while initialization was in flight, or the ref was re-bound to a
//! new native element. The root component keeps the WebView2 in the tree at
//! all times (zero-width column on other pages) so this should be rare, but
//! `poll()` re-requests initialization whenever a page is pending and no
//! request is in flight.

// COM method names keep the SDK's PascalCase.
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_core::Interface;
use windows_reactor::{ElementRef, IntegrationError, WebView2};

/// ICoreWebView2 from the WebView2 SDK. Only the first four methods are
/// declared — `NavigateToString` is the fourth vtable slot after IUnknown, so
/// the layout up to it must match the SDK exactly (verified against
/// webview2-com-sys 0.39.1 bindings).
#[windows_core::interface("76eceacb-0462-4d94-ac83-423a6793775e")]
unsafe trait ICoreWebView2: windows_core::IUnknown {
    fn Settings(&self, settings: *mut *mut core::ffi::c_void) -> windows_core::HRESULT;
    fn Source(&self, uri: *mut windows_core::PWSTR) -> windows_core::HRESULT;
    fn Navigate(&self, uri: windows_core::PCWSTR) -> windows_core::HRESULT;
    fn NavigateToString(&self, html: windows_core::PCWSTR) -> windows_core::HRESULT;
}

/// Give up on an in-flight initialization this old; the completion callback
/// always fires eventually, but a wedged native init must not block retries
/// forever.
const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Issue #63: user-facing threshold for the stalled-init fallback notice —
/// how long the pane may stay black (WebView2 init never completing, issue
/// #1) before the inline "use Open in browser" notice covers it. Deliberately
/// SHORTER than [`INIT_TIMEOUT`]: the notice is UX around the stall, not a
/// retry decision. The init/retry mechanism itself (request_core_web_view2,
/// INIT_TIMEOUT, poll) is untouched — issue #1 remains open.
pub const FALLBACK_NOTICE_THRESHOLD: Duration = Duration::from_secs(8);

/// Issue #63(a): pure decision — should the fallback notice be showing?
/// `elapsed_since_open` is measured from the first Preview click that opened
/// the pane. Pure, unit-tested below.
pub fn fallback_notice_visible(
    preview_open: bool,
    webview_ready: bool,
    elapsed_since_open: Duration,
) -> bool {
    preview_open && !webview_ready && elapsed_since_open >= FALLBACK_NOTICE_THRESHOLD
}

/// Issue #63(c): pure state transition for the notice's shown flag, applied
/// on every poll tick. The notice latches on once the threshold passes while
/// init is stalled, and is dismissed the moment init succeeds
/// (`webview_ready`) or the pane closes — init keeps retrying quietly in the
/// background either way (issue #1's mechanism, untouched; the success path
/// is code-level only on machines where init never completes). Pure,
/// unit-tested below.
pub fn advance_notice(
    shown: bool,
    preview_open: bool,
    webview_ready: bool,
    elapsed_since_open: Duration,
) -> bool {
    if !preview_open || webview_ready {
        return false;
    }
    shown || fallback_notice_visible(preview_open, webview_ready, elapsed_since_open)
}

struct Shared {
    core: Option<ICoreWebView2>,
    /// HTML waiting for the async CoreWebView2 initialization.
    pending: Option<String>,
    in_flight: bool,
    requested_at: Option<Instant>,
    last_error: Option<String>,
}

/// The preview pane's WebView2 binding. Clone-free: owned by the root
/// component, which lives on the UI thread. `log` receives diagnostics
/// (init/navigate results) for the event log.
pub struct Preview {
    element_ref: ElementRef<WebView2>,
    shared: Rc<RefCell<Shared>>,
    log: Rc<dyn Fn(String)>,
}

impl Preview {
    pub fn new(log: Rc<dyn Fn(String)>) -> Self {
        Self {
            element_ref: ElementRef::new(),
            shared: Rc::new(RefCell::new(Shared {
                core: None,
                pending: None,
                in_flight: false,
                requested_at: None,
                last_error: None,
            })),
            log,
        }
    }

    /// Bind the WebView2 view to this preview (`WebView2::new().element_ref(..)`).
    pub fn element_ref(&self) -> &ElementRef<WebView2> {
        &self.element_ref
    }

    /// Render an HTML page in the pane. The first call initializes CoreWebView2
    /// asynchronously; the page is stored and navigated once ready.
    pub fn show(&self, html: &str) {
        {
            let mut s = self.shared.borrow_mut();
            s.pending = Some(html.to_string());
        }
        if self.shared.borrow().core.is_some() {
            navigate_pending(&self.shared, &self.log);
        } else {
            self.ensure_init();
        }
    }

    /// Retry initialization if a page is waiting and no request is in flight
    /// (or the in-flight request has wedged). Called from the root component's
    /// timer tick.
    pub fn poll(&self) {
        let stale = {
            let s = self.shared.borrow();
            s.core.is_none()
                && s.pending.is_some()
                && (!s.in_flight
                    || s.requested_at
                        .is_some_and(|at| at.elapsed() >= INIT_TIMEOUT))
        };
        if stale {
            self.shared.borrow_mut().in_flight = false;
            self.ensure_init();
        }
    }

    /// Take a pending async error, if any (the UI surfaces it as an InfoBar).
    pub fn take_error(&self) -> Option<String> {
        self.shared.borrow_mut().last_error.take()
    }

    /// Issue #63: whether CoreWebView2 init has completed. Read-only state
    /// for the fallback-notice UX; does not touch the init/retry mechanism
    /// (issue #1).
    pub fn is_ready(&self) -> bool {
        self.shared.borrow().core.is_some()
    }

    fn ensure_init(&self) {
        {
            let mut s = self.shared.borrow_mut();
            if s.in_flight || s.core.is_some() {
                return;
            }
            s.in_flight = true;
            s.requested_at = Some(Instant::now());
        }
        let shared = Rc::clone(&self.shared);
        let log = Rc::clone(&self.log);
        let enqueued = self.element_ref.request_core_web_view2(move |result| {
            let mut s = shared.borrow_mut();
            s.in_flight = false;
            s.requested_at = None;
            match result {
                Ok(unknown) => match unknown.cast::<ICoreWebView2>() {
                    Ok(core) => {
                        s.core = Some(core);
                        (log)("webview2-init ok".into());
                        drop(s);
                        navigate_pending(&shared, &log);
                    }
                    Err(e) => {
                        (log)(format!("webview2-cast err {e}"));
                        s.last_error = Some(format!("WebView2 cast: {e}"));
                    }
                },
                Err(IntegrationError::Unavailable) => {
                    // Element not bound / destroyed mid-init / re-bound: the
                    // poll retry re-requests. Log only, no user-facing error.
                    (log)("webview2-init retry (unavailable)".into());
                }
                Err(e) => {
                    (log)(format!("webview2-init err {e:?}"));
                    s.last_error = Some(format!("WebView2 init: {e:?}"));
                }
            }
        });
        if !enqueued {
            // Ref not bound to a rendered element yet; poll() retries.
            let mut s = self.shared.borrow_mut();
            s.in_flight = false;
            s.requested_at = None;
            (self.log)("webview2-init deferred (unbound)".into());
        }
    }

}

/// Navigate the stored page once a core interface exists. On failure the page
/// is put back so a later `show()`/`poll()` retries.
fn navigate_pending(shared: &Rc<RefCell<Shared>>, log: &Rc<dyn Fn(String)>) {
    let (core, html) = {
        let mut s = shared.borrow_mut();
        let Some(core) = s.core.clone() else {
            return;
        };
        let Some(html) = s.pending.take() else {
            return;
        };
        (core, html)
    };
    match navigate(&core, &html) {
        Ok(()) => (log)("webview2-navigate ok".into()),
        Err(e) => {
            (log)(format!("webview2-navigate err {e}"));
            let mut s = shared.borrow_mut();
            s.pending = Some(html);
            s.last_error = Some(e);
        }
    }
}

fn navigate(core: &ICoreWebView2, html: &str) -> Result<(), String> {
    // HSTRING guarantees a null-terminated UTF-16 buffer that outlives the call.
    let wide = windows_core::HSTRING::from(html);
    let hr = unsafe { core.NavigateToString(windows_core::PCWSTR(wide.as_ptr())) };
    hr.ok().map_err(|e| format!("NavigateToString: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn notice_threshold_is_short_and_distinct_from_the_retry_timeout() {
        // Issue #63: the user-facing threshold sits in the 5-10 s band and
        // well below the 30 s init retry timeout — it is UX around the
        // stall, not a retry decision (issue #1's mechanism untouched).
        assert!(FALLBACK_NOTICE_THRESHOLD >= Duration::from_secs(5));
        assert!(FALLBACK_NOTICE_THRESHOLD <= Duration::from_secs(10));
        assert!(FALLBACK_NOTICE_THRESHOLD < INIT_TIMEOUT);
    }

    #[test]
    fn notice_hidden_before_the_threshold() {
        assert!(!fallback_notice_visible(
            true,
            false,
            FALLBACK_NOTICE_THRESHOLD - SECOND
        ));
    }

    #[test]
    fn notice_visible_at_and_past_the_threshold_while_stalled() {
        assert!(fallback_notice_visible(true, false, FALLBACK_NOTICE_THRESHOLD));
        assert!(fallback_notice_visible(
            true,
            false,
            FALLBACK_NOTICE_THRESHOLD + Duration::from_secs(60)
        ));
    }

    #[test]
    fn notice_never_visible_when_init_succeeded_or_pane_closed() {
        // Init succeeded: no notice at any elapsed time (issue #63c — the
        // pane renders the artifact instead).
        assert!(!fallback_notice_visible(true, true, Duration::from_secs(3600)));
        // No pane open: nothing to notice about.
        assert!(!fallback_notice_visible(false, false, Duration::from_secs(3600)));
    }

    #[test]
    fn notice_latches_on_once_the_threshold_passes() {
        // advance_notice keeps the notice shown on later ticks even though
        // each tick re-derives visibility from the elapsed time.
        let mut shown = false;
        shown = advance_notice(shown, true, false, FALLBACK_NOTICE_THRESHOLD - SECOND);
        assert!(!shown);
        shown = advance_notice(shown, true, false, FALLBACK_NOTICE_THRESHOLD);
        assert!(shown);
        shown = advance_notice(shown, true, false, FALLBACK_NOTICE_THRESHOLD + SECOND);
        assert!(shown);
    }

    #[test]
    fn notice_dismisses_when_init_succeeds() {
        // Issue #63(c) acceptance: if init eventually succeeds, the notice
        // disappears. Code-level only on machines where init never completes
        // (issue #1) — this pure transition is the testable seam.
        let shown = advance_notice(true, true, false, FALLBACK_NOTICE_THRESHOLD + SECOND);
        assert!(shown);
        assert!(!advance_notice(shown, true, true, FALLBACK_NOTICE_THRESHOLD + SECOND));
        // And it stays dismissed on subsequent ticks while ready.
        assert!(!advance_notice(false, true, true, Duration::from_secs(3600)));
    }

    #[test]
    fn notice_dismisses_when_the_pane_closes() {
        let shown = advance_notice(true, true, false, FALLBACK_NOTICE_THRESHOLD + SECOND);
        assert!(shown);
        assert!(!advance_notice(shown, false, false, FALLBACK_NOTICE_THRESHOLD + SECOND));
        // A later pane-open session starts hidden again until its own
        // threshold passes.
        assert!(!advance_notice(false, true, false, SECOND));
    }
}
