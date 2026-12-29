//! Knowledge extension desktop host (`src/desktop/ext/`).
//!
//! All UI state, overlays, and interactions for sidecar drawers and glossary term
//! capsules live inside this isolated module so upstream MarkVerse files only carry
//! whisper-thin single-line seams.

pub(crate) mod chart_card;
pub(crate) mod chart_modal;
pub(crate) mod chart_preview;
pub(crate) mod drawer_overlay;
pub(crate) mod drawer_search;
pub(crate) mod glossary_modal;
pub(crate) mod host;
pub(crate) mod left_panel;
pub(crate) mod responsive_table;
pub(crate) mod term_popover;

pub(crate) use host::ExtHost;

use gpui_kit::{Pixels, Point};
use markverse_ext_knowledge::glossary::ResolvedTerm;
use std::ops::Range;

/// Visual styling variant for an inline term capsule span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TermSpanKind {
    /// Explicit `[term](term:...)` with a resolved definition.
    ExplicitResolved,
    /// Explicit `[term](term:)` whose definition is not found yet (dashed hint).
    ExplicitUnresolved,
    /// Auto-matched unmarked glossary term (only when user enables auto-highlight).
    AutoMatched,
}

/// Hit information emitted by `Writer` when the pointer hovers or clicks a term capsule.
#[derive(Clone, Debug, PartialEq)]
pub struct TermHit {
    pub resolved: ResolvedTerm,
    /// ProseMirror document range of the hit term (present for explicit `term:` links).
    pub prose_range: Option<Range<usize>>,
    pub anchor: Point<Pixels>,
}
