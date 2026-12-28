//! Native GPUI recursive block-tree renderer for MarkVerse's ProseMirror engine.
//!
//! Renders the live [`crate::rich_editor::model::Node`] tree directly into
//! GPUI elements (real persistent table grids with in-cell editing, rounded
//! syntax-highlighted code cards with line numbers, GitHub Callouts, nested
//! lists & interactive task checkboxes, inline images, horizontal rules, and
//! hover block controls) while sharing one unified [`ProseLayout`] for
//! cross-block selection, caret placement, IME geometry, and vertical navigation.

mod ai_effects;
mod blocks;
mod bubble_menu;
mod canvas;
mod folding;
mod hooks;
mod images;
mod inline;
mod inline_ai;
mod layout;
mod preview;
mod slash_overlays;
mod text_element;

#[cfg(test)]
mod tests;

pub(in crate::desktop) use blocks::{BlockCtx, render_block_node};
pub(super) use bubble_menu::{
    floating_palette, render_block_drag_ghost, render_prose_bubble_menu, render_prose_link_pill,
    render_table_drag_ghost,
};
pub(super) use canvas::render_prose_canvas;
pub(super) use folding::HeadingFolds;
pub(in crate::desktop) use hooks::{TableBoundsHook, TableRowBoundsProbe};
pub(super) use images::{
    AnimatedGifElement, load_animated_gif, render_image_card, render_inline_badge_image,
};
pub(super) use layout::{
    BlockDrag, ProseLayout, TableDrag, TableDragAxis, TableMultiSelect, TableResize,
    TableResizeAxis,
};
pub(super) use preview::{
    render_markdown_preview_blocks, render_markdown_preview_blocks_in_width,
    render_preview_cell_content,
};
pub(super) use slash_overlays::{render_slash_preview_card, render_slash_table_picker};
