//! Issue #67: pure block planning for the chat view's assistant reply.
//!
//! `message_view` used to assemble the reply bubble inline — the Thoughts
//! section first, then the empty-reply hint, then one view per parsed
//! markdown block in source order — which left that ordering with no
//! regression net beyond `markdown::parse`'s own tests. This module extracts
//! the ordering into a pure function; the view code maps each planned item
//! to its widget exactly as before. Rendering behavior is unchanged: the
//! plan decides only WHAT comes in WHICH order, never how a block looks.

use crate::markdown::{self, Block};

/// One item in an assistant reply's block plan, in render order (top to
/// bottom inside the reply bubble).
#[derive(Clone, Debug, PartialEq)]
pub enum PlannedBlock {
    /// The collapsible Thoughts section (issue #59) — always leads the
    /// bubble when the message carries reasoning.
    Thoughts,
    /// The empty-reply hint (issue #80) — present only while the reply has
    /// no content yet and the generation state yields a hint text.
    Hint(String),
    /// A parsed markdown block, rendered at its source position: prose,
    /// lists, quotes, tables, headers, code cards and artifact cards
    /// interleave exactly as they appear in the message source.
    Markdown(Block),
}

/// Plan the block order of an assistant reply bubble.
///
/// Pure function. `content` is the raw message markdown, `has_thoughts`
/// whether the message carries a reasoning section, and `hint` the
/// empty-reply hint text already resolved from the generation state by the
/// caller ([`crate::app`]'s `empty_reply_hint`). The plan is: Thoughts
/// first when present, then the hint — only when the content is empty and
/// the hint non-empty — then every parsed block in source order. An empty
/// content with no hint and no thoughts yields an empty plan (the bubble
/// renders nothing inside, as before).
pub fn plan_message_blocks(content: &str, has_thoughts: bool, hint: &str) -> Vec<PlannedBlock> {
    let mut plan = Vec::new();
    if has_thoughts {
        plan.push(PlannedBlock::Thoughts);
    }
    if content.is_empty() && !hint.is_empty() {
        plan.push(PlannedBlock::Hint(hint.to_string()));
    }
    plan.extend(
        markdown::parse(content)
            .into_iter()
            .map(PlannedBlock::Markdown),
    );
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::Block;

    /// Short tag per planned item, for order assertions.
    fn tag(p: &PlannedBlock) -> &'static str {
        match p {
            PlannedBlock::Thoughts => "thoughts",
            PlannedBlock::Hint(_) => "hint",
            PlannedBlock::Markdown(Block::Paragraph(_)) => "paragraph",
            PlannedBlock::Markdown(Block::Bullet(_)) => "bullet",
            PlannedBlock::Markdown(Block::Ordered(_)) => "ordered",
            PlannedBlock::Markdown(Block::NestedBullet(_)) => "nested",
            PlannedBlock::Markdown(Block::Quote(_)) => "quote",
            PlannedBlock::Markdown(Block::Table(_)) => "table",
            PlannedBlock::Markdown(Block::Header(_, _)) => "header",
            PlannedBlock::Markdown(Block::Code(_)) => "code",
            PlannedBlock::Markdown(Block::Artifact(_)) => "artifact",
        }
    }

    fn tags(plan: &[PlannedBlock]) -> Vec<&'static str> {
        plan.iter().map(tag).collect()
    }

    #[test]
    fn interleaved_prose_fences_list_and_table_keep_source_order() {
        // Issue #67 acceptance: the crafted interleaved session — prose,
        // an HTML fence (artifact card), a rust fence (code card), a list
        // and a table — plans in exactly source order, with the artifact
        // inline at its fence's position rather than hoisted or appended.
        let md = "Here is the page:\n\n```html\n<p>hi</p>\n```\n\nAnd the code:\n\n```rust\nfn main() {}\n```\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nDone.";
        let plan = plan_message_blocks(md, false, "");
        assert_eq!(
            tags(&plan),
            [
                "paragraph",
                "artifact",
                "paragraph",
                "code",
                "bullet",
                "bullet",
                "table",
                "paragraph",
            ]
        );
        // The artifact keeps its fence language and body at its position.
        let PlannedBlock::Markdown(Block::Artifact(a)) = &plan[1] else {
            panic!("expected the artifact card second, got {:?}", plan[1])
        };
        assert_eq!(a.lang, "html");
        assert_eq!(a.code, "<p>hi</p>");
        // The rust fence stays a code card with its language for the badge.
        let PlannedBlock::Markdown(Block::Code(c)) = &plan[3] else {
            panic!("expected the code card fourth, got {:?}", plan[3])
        };
        assert_eq!(c.lang, "rust");
        assert_eq!(c.badge_label(), "RUST");
    }

    #[test]
    fn thoughts_section_leads_the_plan() {
        // Issue #59 ordering: the Thoughts section renders above everything
        // else in the bubble, before any markdown block.
        let plan = plan_message_blocks("answer text", true, "");
        assert_eq!(tags(&plan), ["thoughts", "paragraph"]);
        // Without reasoning there is no Thoughts item at all.
        let plan = plan_message_blocks("answer text", false, "");
        assert_eq!(tags(&plan), ["paragraph"]);
    }

    #[test]
    fn hint_appears_only_for_empty_content_with_a_hint() {
        // Issue #80 ordering: the empty-reply hint sits where the content
        // would be — after Thoughts, before nothing else — and only while
        // the reply is empty and the state yields a hint.
        let plan = plan_message_blocks("", false, "…");
        assert_eq!(
            plan,
            vec![PlannedBlock::Hint("…".to_string())]
        );
        // Thoughts still lead when both are present.
        let plan = plan_message_blocks("", true, "waking the model — large models can take ~30 s…");
        assert_eq!(
            tags(&plan),
            ["thoughts", "hint"]
        );
        // No hint text (idle) means no hint item, even when empty.
        assert!(plan_message_blocks("", false, "").is_empty());
        // Non-empty content never shows the hint, hint text or not.
        let plan = plan_message_blocks("partial reply", false, "…");
        assert_eq!(tags(&plan), ["paragraph"]);
    }

    #[test]
    fn plan_matches_parse_output_block_for_block() {
        // The plan's markdown items are exactly parse's output in order —
        // the extraction adds ordering context, never reorders or drops.
        let md = "> quoted\n\n1. first\n2. second\n\n## head\n\n```\nplain\n```";
        let plan = plan_message_blocks(md, false, "");
        let parsed = markdown::parse(md);
        let planned: Vec<&Block> = plan
            .iter()
            .filter_map(|p| match p {
                PlannedBlock::Markdown(b) => Some(b),
                _ => None,
            })
            .collect();
        assert_eq!(planned, parsed.iter().collect::<Vec<_>>());
        assert_eq!(
            tags(&plan),
            ["quote", "ordered", "ordered", "header", "code"]
        );
    }
}
