//! Windows clipboard write for the code-block Copy button (issue #58).
//!
//! Spike result: windows-reactor 0.101 exposes no clipboard API (its only
//! clipboard mentions are UIAutomation `CanPasteClipboardContent` property
//! ids in the generated bindings, unrelated to writing). The fallback is raw
//! Win32 through `windows-sys` 0.101 — already in the local registry cache
//! and version-aligned with the windows-core 0.101 in the dependency tree —
//! using the classic OpenClipboard / EmptyClipboard / SetClipboardData
//! sequence with a GlobalAlloc'd UTF-16 buffer.

use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
};

/// `CF_UNICODETEXT`. windows-sys declares it under `Win32_System_Ole`; it is
/// the fixed value 13, defined here to avoid pulling in the Ole feature.
const CF_UNICODETEXT: u32 = 13;

/// How many times [`set_text`] retries `OpenClipboard` before giving up; the
/// clipboard is commonly held open by another process for a few milliseconds.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

/// Encode `text` as null-terminated UTF-16 code units, the exact byte layout
/// `CF_UNICODETEXT` expects. Pure and unit-tested; the Win32 calls around it
/// are not.
fn wide_null(text: &str) -> Vec<u16> {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    units
}

/// Write `text` to the Windows clipboard as Unicode text. On success the
/// system owns the allocated buffer (freeing it would corrupt the
/// clipboard); on every failure path the buffer is freed here.
pub fn set_text(text: &str) -> Result<(), String> {
    let units = wide_null(text);
    let bytes = units.len() * std::mem::size_of::<u16>();

    // SAFETY: all calls are the documented Win32 clipboard sequence. The
    // buffer outlives the SetClipboardData call that hands it to the system,
    // and is freed exactly once on the failure paths below.
    unsafe {
        let mut opened = false;
        for attempt in 0..OPEN_ATTEMPTS {
            // A null HWND associates the clipboard with the current task.
            if OpenClipboard(std::ptr::null_mut()) != 0 {
                opened = true;
                break;
            }
            if attempt + 1 < OPEN_ATTEMPTS {
                std::thread::sleep(OPEN_RETRY_DELAY);
            }
        }
        if !opened {
            return Err("OpenClipboard failed (clipboard held by another process)".into());
        }

        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err("EmptyClipboard failed".to_string());
            }
            let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if mem.is_null() {
                return Err("GlobalAlloc failed".to_string());
            }
            let locked = GlobalLock(mem);
            if locked.is_null() {
                GlobalFree(mem);
                return Err("GlobalLock failed".to_string());
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), locked as *mut u16, units.len());
            GlobalUnlock(mem);
            if SetClipboardData(CF_UNICODETEXT, mem as HANDLE).is_null() {
                GlobalFree(mem);
                return Err("SetClipboardData failed".to_string());
            }
            // Ownership of `mem` passed to the system on success.
            Ok(())
        })();

        CloseClipboard();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_null_terminates_and_encodes_utf16() {
        assert_eq!(wide_null(""), vec![0]);
        assert_eq!(wide_null("ab"), vec![b'a' as u16, b'b' as u16, 0]);
    }

    #[test]
    fn wide_null_handles_non_bmp_as_surrogate_pair() {
        // U+1F600 GRINNING FACE encodes as the surrogate pair D83D DE00.
        assert_eq!(wide_null("\u{1F600}"), vec![0xD83D, 0xDE00, 0]);
    }

    #[test]
    fn wide_null_keeps_embedded_newlines_and_crlf() {
        // The clipboard text is exactly what the caller passes; LF/CRLF
        // normalization happens upstream in markdown::parse, not here.
        assert_eq!(
            wide_null("a\r\nb\nc"),
            vec![b'a' as u16, b'\r' as u16, b'\n' as u16, b'b' as u16, b'\n' as u16, b'c' as u16, 0]
        );
    }
}
