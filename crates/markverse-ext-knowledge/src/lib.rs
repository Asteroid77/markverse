//! Renderer-independent domain crate for MarkVerse knowledge extensions:
//! 1. Sidecar Markdown drawers (`.markverse/drawers/<doc-key>/`) so main documents stay clean.
//! 2. Glossary term capsules (`[term](term:...)`, `*[term]: def`, workspace & global custom terms).
//! 3. Pure-CSS CSP-safe HTML export enhancement.

pub mod config;
pub mod drawer_store;
pub mod export_ext;
pub mod glossary;
pub mod responsive_table;
