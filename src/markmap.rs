//! Pure-Rust Markmap (Markdown → interactive mindmap) parser, tidy horizontal tree
//! layout engine, and theme-aware SVG renderer.
//!
//! Shared across Core, GPUI desktop (both inline ```` ```markmap ```` blocks and the
//! whole-document interactive Mindmap View), HTML/PDF/Word exports, and macOS QuickLook.

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use std::collections::HashSet;

/// A single logical node in a parsed Markmap tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MindNode {
    /// Stable hash identifier used to preserve collapse state across live edits.
    pub id: u64,
    /// Plain display text extracted from the heading or list item.
    pub label: String,
    /// Tree depth (`0` = root, `1` = primary branch, ...).
    pub depth: u8,
    /// 0-based line number in the source Markdown (for click-to-jump navigation).
    pub source_line: usize,
    /// Optional GFM task list state (`Some(true)` = checked, `Some(false)` = unchecked).
    pub checked: Option<bool>,
    pub children: Vec<MindNode>,
}

impl MindNode {
    /// Total number of descendants below this node.
    pub fn descendant_count(&self) -> usize {
        self.children.iter().map(|c| 1 + c.descendant_count()).sum()
    }

    /// Total nodes in this subtree including `self`.
    pub fn total_nodes(&self) -> usize {
        1 + self.descendant_count()
    }
}

/// Branch expansion direction for Markmap layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MarkmapLayoutMode {
    /// Classic Markmap style: root on the left, all branches expand rightward.
    #[default]
    Right,
    /// Balanced XMind style: root centered, primary branches split evenly left & right.
    Balanced,
}

/// Visual theme/style preset for Markmap nodes and connectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MarkmapStyle {
    /// Structured editorial cards with accent root and leaf color bars.
    #[default]
    Cards,
    /// Classic Markmap.js underline branches: frameless text resting on colored
    /// underlines with hollow junction circles and baseline-to-baseline curves.
    Underline,
    /// Modern XMind/MindNode soft-tinted rounded pills with bold branch colors.
    Pills,
    /// Clean orthogonal right-angle elbow connectors with restrained monochrome structure.
    Elbow,
}

impl MarkmapStyle {
    pub fn next(self) -> Self {
        match self {
            Self::Cards => Self::Underline,
            Self::Underline => Self::Pills,
            Self::Pills => Self::Elbow,
            Self::Elbow => Self::Cards,
        }
    }
}

/// Which side of the root a positioned node lives on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeSide {
    Center,
    Right,
    Left,
}

/// A laid-out node box ready for GPUI canvas painting or SVG export.
#[derive(Clone, Debug)]
pub struct LayoutNode {
    pub id: u64,
    pub parent_id: Option<u64>,
    pub label: String,
    pub lines: Vec<String>,
    pub depth: u8,
    pub branch_idx: usize,
    pub side: NodeSide,
    pub source_line: usize,
    pub checked: Option<bool>,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub font_size: f32,
    pub line_height: f32,
    pub has_children: bool,
    pub collapsed: bool,
    pub hidden_count: usize,
    /// Exact center `(x, y)` of the interactive fold/expand dot, if `has_children`.
    pub fold_dot: Option<(f32, f32)>,
}

/// A smooth cubic Bézier connector between a parent and child node.
#[derive(Clone, Copy, Debug)]
pub struct LayoutEdge {
    pub parent_id: u64,
    pub child_id: u64,
    pub x0: f32,
    pub y0: f32,
    pub cx0: f32,
    pub cy0: f32,
    pub cx1: f32,
    pub cy1: f32,
    pub x1: f32,
    pub y1: f32,
    pub branch_idx: usize,
    pub stroke_width: f32,
}

/// Complete positioned Markmap scene.
#[derive(Clone, Debug)]
pub struct MarkmapLayout {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<LayoutNode>,
    pub edges: Vec<LayoutEdge>,
    pub total_nodes: usize,
}

impl MarkmapLayout {
    /// Return a copy of this layout with manual per-node `(dx, dy)` drag offsets applied
    /// intelligently:
    /// 1. **Subtree coupling**: dragging a branch moves its entire descendant subtree
    ///    (including children that were collapsed during the drag and expanded later).
    /// 2. **Sibling anti-overlap**: if manual dragging or expansion causes sibling
    ///    subtrees to collide, lower overlapping subtrees are pushed down cleanly
    ///    with `V_GAP` breathing room.
    /// 3. **Side-aware Bézier routing**: edge endpoints dynamically attach to the
    ///    nearest left/right face of parent and child so curves never cut through text.
    pub fn with_node_offsets(&self, offsets: &std::collections::HashMap<u64, (f32, f32)>) -> Self {
        if offsets.is_empty() {
            return self.clone();
        }
        let mut out = self.clone();
        let id_to_idx: std::collections::HashMap<u64, usize> = out
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i))
            .collect();

        // 1. Subtree offset inheritance: accumulate ancestor offsets down the tree.
        let mut inherited: Vec<(f32, f32)> = Vec::with_capacity(out.nodes.len());
        for n in &out.nodes {
            let mut acc_dx = 0.0_f32;
            let mut acc_dy = 0.0_f32;
            let mut cur_id = Some(n.id);
            let mut guard = 0usize;
            while let Some(id) = cur_id {
                if guard > 64 {
                    break;
                }
                guard += 1;
                if let Some(&(dx, dy)) = offsets.get(&id) {
                    acc_dx += dx;
                    acc_dy += dy;
                }
                cur_id = id_to_idx.get(&id).and_then(|&idx| out.nodes[idx].parent_id);
            }
            inherited.push((acc_dx, acc_dy));
        }

        for (n, &(dx, dy)) in out.nodes.iter_mut().zip(inherited.iter()) {
            if dx != 0.0 || dy != 0.0 {
                n.x += dx;
                n.y += dy;
                if let Some((ref mut fx, ref mut fy)) = n.fold_dot {
                    *fx += dx;
                    *fy += dy;
                }
            }
        }

        // 1b. Outgoing-side horizontal constraint (top-down by depth):
        //     non-root branches always stay on the outgoing side of their parent's `○`
        //     junction so dragging never makes a child collide with its parent's incoming edge.
        let mut children_of: std::collections::HashMap<usize, Vec<usize>> =
            std::collections::HashMap::new();
        for (idx, n) in out.nodes.iter().enumerate() {
            if let Some(pid) = n.parent_id
                && let Some(&pidx) = id_to_idx.get(&pid)
            {
                children_of.entry(pidx).or_default().push(idx);
            }
        }

        let collect_subtree = |root_idx: usize,
                               children_map: &std::collections::HashMap<usize, Vec<usize>>|
         -> Vec<usize> {
            let mut result = Vec::new();
            let mut stack = vec![root_idx];
            while let Some(cur) = stack.pop() {
                result.push(cur);
                if let Some(kids) = children_map.get(&cur) {
                    stack.extend(kids.iter().copied());
                }
            }
            result
        };

        let mut order_top_down: Vec<usize> = (0..out.nodes.len()).collect();
        order_top_down.sort_by_key(|&i| out.nodes[i].depth);
        for idx in order_top_down {
            let Some(pid) = out.nodes[idx].parent_id else {
                continue;
            };
            let Some(&pidx) = id_to_idx.get(&pid) else {
                continue;
            };
            // Only constrain children of non-root parents (root may branch left & right).
            if out.nodes[pidx].depth == 0 {
                continue;
            }
            let p_side = out.nodes[pidx].side;
            let p_x = out.nodes[pidx].x;
            let p_w = out.nodes[pidx].w;
            let c_x = out.nodes[idx].x;
            let c_w = out.nodes[idx].w;
            let shift_x = match p_side {
                NodeSide::Left => {
                    let max_right = p_x - 28.0;
                    if c_x + c_w > max_right {
                        max_right - (c_x + c_w)
                    } else {
                        0.0
                    }
                }
                NodeSide::Right | NodeSide::Center => {
                    let min_left = p_x + p_w + 28.0;
                    if c_x < min_left { min_left - c_x } else { 0.0 }
                }
            };
            if shift_x != 0.0 {
                for m in collect_subtree(idx, &children_of) {
                    let n = &mut out.nodes[m];
                    n.x += shift_x;
                    if let Some((ref mut fx, _)) = n.fold_dot {
                        *fx += shift_x;
                    }
                }
            }
        }

        // 2. Smart sibling subtree anti-overlap pass (bottom-up by depth).
        let mut parent_indices: Vec<usize> = children_of
            .iter()
            .filter_map(|(&pidx, kids)| (kids.len() >= 2).then_some(pidx))
            .collect();
        // Process deepest parents first so inner subtree bounds settle before outer siblings.
        parent_indices.sort_by(|&a, &b| out.nodes[b].depth.cmp(&out.nodes[a].depth));

        for pidx in parent_indices {
            let mut kids = children_of[&pidx].clone();
            kids.sort_by(|&a, &b| {
                let ya = out.nodes[a].y + out.nodes[a].h * 0.5;
                let yb = out.nodes[b].y + out.nodes[b].h * 0.5;
                ya.total_cmp(&yb).then_with(|| a.cmp(&b))
            });

            let mut placed_bboxes: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(kids.len());
            for &kid_idx in &kids {
                let members = collect_subtree(kid_idx, &children_of);
                let mut min_x = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for &m in &members {
                    let n = &out.nodes[m];
                    min_x = min_x.min(n.x);
                    max_x = max_x.max(n.x + n.w);
                    min_y = min_y.min(n.y);
                    max_y = max_y.max(n.y + n.h);
                }

                let mut push_y = 0.0_f32;
                for &(px0, px1, _py0, py1) in &placed_bboxes {
                    let h_overlap = px1 + 12.0 > min_x && max_x + 12.0 > px0;
                    if h_overlap && py1 + V_GAP > min_y + push_y {
                        push_y = (py1 + V_GAP) - min_y;
                    }
                }

                if push_y > 0.0 {
                    for &m in &members {
                        let n = &mut out.nodes[m];
                        n.y += push_y;
                        if let Some((_, ref mut fy)) = n.fold_dot {
                            *fy += push_y;
                        }
                    }
                    min_y += push_y;
                    max_y += push_y;
                }

                placed_bboxes.push((min_x, max_x, min_y, max_y));
            }
        }

        // 3. Recompute side-aware cubic Bézier edges from settled node boxes.
        out.recompute_edges();
        out
    }

    /// Recompute all cubic Bézier edge endpoints and control points from current node boxes,
    /// automatically selecting left/right attachment faces so curves never cut through text.
    pub fn recompute_edges(&mut self) {
        self.recompute_edges_for_style(MarkmapStyle::Cards);
    }

    /// Recompute edge endpoints, control points, and fold-dot anchor heights for the given [`MarkmapStyle`].
    pub fn recompute_edges_for_style(&mut self, style: MarkmapStyle) {
        let id_to_idx: std::collections::HashMap<u64, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i))
            .collect();

        // In `Underline` style, align single-child / middle-child baselines dead-level with
        // their parent's underline when heights differ slightly (e.g. root vs level-1 font size),
        // keeping horizontal chains razor-straight instead of having a slight 4px wiggle.
        if style == MarkmapStyle::Underline {
            let mut children_of: std::collections::HashMap<usize, Vec<usize>> =
                std::collections::HashMap::new();
            for (idx, n) in self.nodes.iter().enumerate() {
                if let Some(pid) = n.parent_id
                    && let Some(&pidx) = id_to_idx.get(&pid)
                {
                    children_of.entry(pidx).or_default().push(idx);
                }
            }
            let mut top_down: Vec<usize> = (0..self.nodes.len()).collect();
            top_down.sort_by_key(|&i| self.nodes[i].depth);
            for pidx in top_down {
                let Some(kids) = children_of.get(&pidx) else {
                    continue;
                };
                if kids.is_empty() {
                    continue;
                }
                let p_uy = self.nodes[pidx].y + self.nodes[pidx].h - 1.0;
                // Align single child, or center child of an odd-numbered sibling group.
                let ref_kid = if kids.len() == 1 {
                    Some(kids[0])
                } else if kids.len() % 2 == 1 {
                    Some(kids[kids.len() / 2])
                } else {
                    None
                };
                if let Some(kidx) = ref_kid {
                    let k_uy = self.nodes[kidx].y + self.nodes[kidx].h - 1.0;
                    let delta = p_uy - k_uy;
                    // Only correct small layout height mismatches (never fight intentional drags).
                    if delta.abs() > 0.1 && delta.abs() <= 18.0 {
                        let mut stack: Vec<usize> = kids.clone();
                        while let Some(cur) = stack.pop() {
                            self.nodes[cur].y += delta;
                            if let Some((_, ref mut fy)) = self.nodes[cur].fold_dot {
                                *fy += delta;
                            }
                            if let Some(grandkids) = children_of.get(&cur) {
                                stack.extend(grandkids.iter().copied());
                            }
                        }
                    }
                }
            }
        }

        let anchor_y = |n: &LayoutNode| -> f32 {
            match style {
                MarkmapStyle::Underline => n.y + n.h - 1.0,
                MarkmapStyle::Cards | MarkmapStyle::Pills | MarkmapStyle::Elbow => n.y + n.h * 0.5,
            }
        };
        for n in &mut self.nodes {
            let ay = anchor_y(n);
            let ux = match n.side {
                NodeSide::Left => n.x,
                NodeSide::Right | NodeSide::Center => n.x + n.w,
            };
            if let Some((ref mut fx, ref mut fy)) = n.fold_dot {
                *fy = ay;
                if style == MarkmapStyle::Underline {
                    *fx = ux;
                }
            }
        }
        for e in &mut self.edges {
            if let (Some(&pidx), Some(&cidx)) =
                (id_to_idx.get(&e.parent_id), id_to_idx.get(&e.child_id))
            {
                let p = &self.nodes[pidx];
                let c = &self.nodes[cidx];
                // Non-root parents always exit from their dedicated outgoing `○` side;
                // only root (`depth == 0`) adapts left/right dynamically.
                let go_right = if p.depth >= 1 {
                    p.side != NodeSide::Left
                } else {
                    (c.x + c.w * 0.5) >= (p.x + p.w * 0.5)
                };
                e.x0 = if go_right { p.x + p.w } else { p.x };
                e.y0 = anchor_y(p);
                e.x1 = if go_right { c.x } else { c.x + c.w };
                e.y1 = anchor_y(c);
                let dir = if go_right { 1.0 } else { -1.0 };
                let bend = (e.x1 - e.x0).abs().max(40.0) * 0.48 * dir;
                e.cx0 = e.x0 + bend;
                e.cy0 = e.y0;
                e.cx1 = e.x1 - bend;
                e.cy1 = e.y1;
            }
        }
    }
}

/// Theme-aware color palette for rendering Markmap in SVG or GPUI.
#[derive(Clone, Copy, Debug)]
pub struct MarkmapPalette {
    pub bg: u32,
    pub surface: u32,
    pub ink: u32,
    pub muted: u32,
    pub edge: u32,
    pub accent: u32,
    pub dark: bool,
    pub branches: [u32; 6],
}

impl MarkmapPalette {
    pub fn from_theme(
        bg: u32,
        surface: u32,
        ink: u32,
        muted: u32,
        edge: u32,
        accent: u32,
        dark: bool,
    ) -> Self {
        let branches = if dark {
            [
                accent, 0x60A5FA, // sky blue
                0x34D399, // emerald
                0xFBBF24, // amber
                0xC084FC, // violet
                0xFB7185, // rose
            ]
        } else {
            [
                accent, 0x2563EB, // royal blue
                0x059669, // emerald
                0xD97706, // amber
                0x7C3AED, // violet
                0xE11D48, // rose
            ]
        };
        Self {
            bg,
            surface,
            ink,
            muted,
            edge,
            accent,
            dark,
            branches,
        }
    }

    pub fn branch_color(&self, branch_idx: usize) -> u32 {
        self.branches[branch_idx % self.branches.len()]
    }

    /// Rich 8-color harmonious palette for `MarkmapStyle::Underline`, varying per sub-branch
    /// just like classic Markmap.js diagrams.
    pub fn underline_color(&self, node_id: u64, branch_idx: usize, depth: u8) -> u32 {
        let table: [u32; 8] = if self.dark {
            [
                0x60A5FA, // blue
                0xF59E0B, // amber
                0x34D399, // green
                0xF87171, // red
                0xC084FC, // purple
                0xD97757, // terracotta
                0xF472B6, // pink
                0x2DD4BF, // teal
            ]
        } else {
            [
                0x2563EB, // blue
                0xD97706, // orange
                0x16A34A, // green
                0xDC2626, // red
                0x9333EA, // purple
                0x8B5A3C, // warm brown
                0xC060A1, // rose
                0x0D9488, // teal
            ]
        };
        if depth == 0 {
            return table[0];
        }
        let idx = if depth == 1 {
            (branch_idx + 1) % table.len()
        } else {
            ((node_id as usize)
                .wrapping_add(branch_idx)
                .wrapping_add(usize::from(depth)))
                % table.len()
        };
        table[idx]
    }
}

impl Default for MarkmapPalette {
    fn default() -> Self {
        Self::from_theme(
            0xFFFFFF, 0xF7F7F8, 0x1F2328, 0x6E7781, 0xE5E7EB, 0xD16441, false,
        )
    }
}

/// Parse a Markdown document (or ```` ```markmap ```` snippet) into a [`MindNode`] tree.
///
/// Extracts:
/// - ATX/Setext headings (`H1`–`H6`) as nested topic branches
/// - Bullet, ordered, and task lists (`-`, `1.`, `- [x]`) under their parent heading or root
/// - Inline text, code spans, and link labels
///
/// Ordinary body paragraphs are intentionally omitted so the mindmap stays scannable.
pub fn parse_markmap_tree(markdown: &str, fallback_title: &str) -> MindNode {
    // Precompute byte offsets of line starts for fast O(log N) byte -> 0-based line lookup.
    let mut line_starts = vec![0usize];
    for (idx, b) in markdown.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }
    let line_at = |offset: usize| -> usize {
        line_starts
            .partition_point(|&start| start <= offset)
            .saturating_sub(1)
    };

    #[derive(Debug)]
    struct RawNode {
        rank: u8, // 1..=6 for H1..H6, 10 + list_depth for list items
        label: String,
        source_line: usize,
        checked: Option<bool>,
        children: Vec<RawNode>,
    }

    let mut root_children: Vec<RawNode> = Vec::new();
    // Stack of indices into `root_children` describing the current heading ancestry.
    // Each entry is `(heading_rank, child_index_in_parent)`.
    let mut heading_path: Vec<(u8, usize)> = Vec::new();
    // Stack of open list items relative to the current heading node.
    // Each entry is `(list_depth, child_index_in_parent)`.
    let mut list_path: Vec<(u8, usize)> = Vec::new();

    let push_under_path =
        |root_children: &mut Vec<RawNode>, path: &[(u8, usize)], node: RawNode| -> usize {
            let mut cursor = root_children;
            for &(_, idx) in path {
                cursor = &mut cursor[idx].children;
            }
            cursor.push(node);
            cursor.len() - 1
        };

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_STRIKETHROUGH);

    let mut in_heading: Option<(u8, usize, String)> = None;
    let mut list_depth: u8 = 0;
    // Active list item being accumulated before any nested sub-list starts.
    let mut active_item: Option<(u8, usize, String, Option<bool>, bool)> = None;
    let mut in_code_block = false;

    let flush_active_item = |active_item: &mut Option<(u8, usize, String, Option<bool>, bool)>,
                             root_children: &mut Vec<RawNode>,
                             heading_path: &[(u8, usize)],
                             list_path: &mut Vec<(u8, usize)>| {
        if let Some((depth, line, label, checked, already_pushed)) = active_item.as_mut()
            && !*already_pushed
        {
            let clean = normalize_label(label);
            if !clean.is_empty() {
                let rank = 10u8.saturating_add(*depth);
                while list_path.last().is_some_and(|&(r, _)| r >= rank) {
                    list_path.pop();
                }
                let mut full_path = Vec::with_capacity(heading_path.len() + list_path.len());
                full_path.extend_from_slice(heading_path);
                full_path.extend_from_slice(list_path);
                let idx = push_under_path(
                    root_children,
                    &full_path,
                    RawNode {
                        rank,
                        label: clean,
                        source_line: *line,
                        checked: *checked,
                        children: Vec::new(),
                    },
                );
                list_path.push((rank, idx));
                *already_pushed = true;
            }
        }
    };

    for (event, range) in Parser::new_ext(markdown, opts).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            _ if in_code_block => {}
            Event::Start(Tag::Heading { level, .. }) => {
                let rank = match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                };
                in_heading = Some((rank, line_at(range.start), String::new()));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((rank, line, text)) = in_heading.take() {
                    let clean = normalize_label(&text);
                    if !clean.is_empty() {
                        list_path.clear();
                        while heading_path.last().is_some_and(|&(r, _)| r >= rank) {
                            heading_path.pop();
                        }
                        let idx = push_under_path(
                            &mut root_children,
                            &heading_path,
                            RawNode {
                                rank,
                                label: clean,
                                source_line: line,
                                checked: None,
                                children: Vec::new(),
                            },
                        );
                        heading_path.push((rank, idx));
                    }
                }
            }
            Event::Start(Tag::List(_)) => {
                // If we are entering a nested sub-list inside an item, flush the parent item first!
                flush_active_item(
                    &mut active_item,
                    &mut root_children,
                    &heading_path,
                    &mut list_path,
                );
                list_depth = list_depth.saturating_add(1);
            }
            Event::End(TagEnd::List(_)) => {
                let closing_rank = 10u8.saturating_add(list_depth);
                while list_path.last().is_some_and(|&(r, _)| r >= closing_rank) {
                    list_path.pop();
                }
                list_depth = list_depth.saturating_sub(1);
            }
            Event::Start(Tag::Item) => {
                active_item = Some((list_depth, line_at(range.start), String::new(), None, false));
            }
            Event::End(TagEnd::Item) => {
                flush_active_item(
                    &mut active_item,
                    &mut root_children,
                    &heading_path,
                    &mut list_path,
                );
                active_item = None;
            }
            Event::TaskListMarker(done) => {
                if let Some(item) = active_item.as_mut() {
                    item.3 = Some(done);
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if let Some((_, _, ref mut buf)) = in_heading {
                    buf.push_str(&t);
                } else if let Some((_, _, ref mut buf, _, false)) = active_item {
                    buf.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if let Some((_, _, ref mut buf)) = in_heading {
                    buf.push(' ');
                } else if let Some((_, _, ref mut buf, _, false)) = active_item {
                    buf.push(' ');
                }
            }
            _ => {}
        }
    }

    fn convert(raw: RawNode, parent_id: u64, ordinal: usize, depth: u8) -> MindNode {
        let id = hash_node_id(parent_id, ordinal, &raw.label);
        let children = raw
            .children
            .into_iter()
            .enumerate()
            .map(|(i, c)| convert(c, id, i, depth.saturating_add(1)))
            .collect();
        MindNode {
            id,
            label: raw.label,
            depth,
            source_line: raw.source_line,
            checked: raw.checked,
            children,
        }
    }

    // If the document has a single top-level H1 (or single top-level node), promote it to root.
    if root_children.len() == 1 && root_children[0].rank == 1 {
        let single = root_children.remove(0);
        return convert(single, 0x517C_C1B7_2722_0A95, 0, 0);
    }

    let root_label = {
        let t = fallback_title.trim();
        if t.is_empty() {
            "Mindmap".to_owned()
        } else {
            t.to_owned()
        }
    };
    let root_id = hash_node_id(0x517C_C1B7_2722_0A95, 0, &root_label);
    let children = root_children
        .into_iter()
        .enumerate()
        .map(|(i, c)| convert(c, root_id, i, 1))
        .collect();
    MindNode {
        id: root_id,
        label: root_label,
        depth: 0,
        source_line: 0,
        checked: None,
        children,
    }
}

fn normalize_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn hash_node_id(parent_id: u64, ordinal: usize, label: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ parent_id.rotate_left(7);
    for b in (ordinal as u64).to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    for b in label.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Estimate visual width of `text` in pixels for `font_size` (CJK-aware, conservative so GPUI
/// never clips or ellipsizes short headings).
fn estimate_text_width(text: &str, font_size: f32) -> f32 {
    let mut units = 0.0_f32;
    for ch in text.chars() {
        let u = if ch.is_ascii() {
            if ch.is_ascii_uppercase() || matches!(ch, 'm' | 'w' | 'M' | 'W' | '@' | '%') {
                0.76
            } else if matches!(
                ch,
                'i' | 'l' | 'I' | '1' | '.' | ',' | ':' | ';' | '!' | '|' | ' '
            ) {
                0.40
            } else {
                0.64
            }
        } else if ('\u{2E80}'..='\u{9FFF}').contains(&ch)
            || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
            || ('\u{F900}'..='\u{FAFF}').contains(&ch)
            || ('\u{FF00}'..='\u{FFEF}').contains(&ch)
        {
            1.14
        } else {
            0.95
        };
        units += u;
    }
    units * font_size
}

/// Wrap a node label cleanly to stay within `max_width` pixels (at most 4 lines).
fn wrap_node_label(label: &str, font_size: f32, max_width: f32) -> Vec<String> {
    if estimate_text_width(label, font_size) <= max_width {
        return vec![label.to_owned()];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut cur_w = 0.0_f32;

    for ch in label.chars() {
        let cw = estimate_text_width(&ch.to_string(), font_size);
        if cur_w + cw > max_width && !current.is_empty() {
            // Try to break on a space near the end for Latin words.
            if let Some(sp) = current.rfind(' ')
                && sp > current.len() / 2
            {
                let rest = current[sp + 1..].to_owned();
                current.truncate(sp);
                lines.push(current.trim_end().to_owned());
                current = rest;
                current.push(ch);
                cur_w = estimate_text_width(&current, font_size);
            } else {
                lines.push(current.trim_end().to_owned());
                current.clear();
                if !ch.is_whitespace() {
                    current.push(ch);
                    cur_w = cw;
                } else {
                    cur_w = 0.0;
                }
            }
            if lines.len() >= 3 {
                // Cap at 4 lines with ellipsis on the final line.
                let mut tail = current;
                while estimate_text_width(&tail, font_size) > max_width - font_size {
                    tail.pop();
                }
                if !tail.is_empty() {
                    tail.push('…');
                    lines.push(tail);
                }
                return lines;
            }
        } else {
            current.push(ch);
            cur_w += cw;
        }
    }
    if !current.trim().is_empty() {
        lines.push(current.trim().to_owned());
    }
    if lines.is_empty() {
        lines.push(label.to_owned());
    }
    lines
}

fn node_style_metrics(depth: u8) -> (f32, f32, f32, f32, f32) {
    // (font_size, line_height, pad_x, pad_y, max_text_w)
    match depth {
        0 => (15.5, 22.0, 20.0, 10.0, 280.0),
        1 => (13.5, 19.5, 15.0, 7.5, 260.0),
        _ => (12.5, 18.5, 13.0, 6.0, 260.0),
    }
}

struct MeasuredTree<'a> {
    node: &'a MindNode,
    lines: Vec<String>,
    w: f32,
    h: f32,
    font_size: f32,
    line_height: f32,
    subtree_h: f32,
    collapsed: bool,
    hidden_count: usize,
    children: Vec<MeasuredTree<'a>>,
}

const V_GAP: f32 = 12.0;
const H_GAP: f32 = 52.0;
const CANVAS_PAD: f32 = 36.0;

fn measure_tree<'a>(
    node: &'a MindNode,
    collapsed_set: &HashSet<u64>,
    max_depth: Option<u8>,
) -> MeasuredTree<'a> {
    let (font_size, line_height, pad_x, pad_y, max_text_w) = node_style_metrics(node.depth);
    let bold_scale = if node.depth <= 1 { 1.08 } else { 1.0 };
    let prefix_w = if node.checked.is_some() { 22.0 } else { 0.0 };
    let lines = wrap_node_label(&node.label, font_size * bold_scale, max_text_w - prefix_w);
    let text_w = lines
        .iter()
        .map(|l| estimate_text_width(l, font_size * bold_scale))
        .fold(0.0_f32, f32::max);
    let w = (text_w + prefix_w + pad_x * 2.0 + 10.0).max(64.0);
    let h = (lines.len() as f32 * line_height + pad_y * 2.0).max(line_height + pad_y * 2.0);

    let is_depth_capped = max_depth.is_some_and(|d| node.depth >= d);
    let collapsed =
        !node.children.is_empty() && (collapsed_set.contains(&node.id) || is_depth_capped);
    let hidden_count = if collapsed {
        node.descendant_count()
    } else {
        0
    };

    let children: Vec<MeasuredTree<'a>> = if collapsed {
        Vec::new()
    } else {
        node.children
            .iter()
            .map(|c| measure_tree(c, collapsed_set, max_depth))
            .collect()
    };

    let children_h = if children.is_empty() {
        0.0
    } else {
        children.iter().map(|c| c.subtree_h).sum::<f32>()
            + V_GAP * (children.len().saturating_sub(1) as f32)
    };
    let subtree_h = h.max(children_h);

    MeasuredTree {
        node,
        lines,
        w,
        h,
        font_size,
        line_height,
        subtree_h,
        collapsed,
        hidden_count,
        children,
    }
}

#[allow(clippy::too_many_arguments)]
fn place_subtree(
    tree: &MeasuredTree<'_>,
    parent_id: Option<u64>,
    x_edge: f32,
    y_center: f32,
    side: NodeSide,
    branch_idx: usize,
    nodes: &mut Vec<LayoutNode>,
    edges: &mut Vec<LayoutEdge>,
) {
    let x = match side {
        NodeSide::Left => x_edge - tree.w,
        NodeSide::Right | NodeSide::Center => x_edge,
    };
    let y = y_center - tree.h * 0.5;
    let has_children = !tree.node.children.is_empty();
    let fold_dot = has_children.then_some(match side {
        NodeSide::Left => (x - 7.0, y_center),
        NodeSide::Right | NodeSide::Center => (x + tree.w + 7.0, y_center),
    });

    nodes.push(LayoutNode {
        id: tree.node.id,
        parent_id,
        label: tree.node.label.clone(),
        lines: tree.lines.clone(),
        depth: tree.node.depth,
        branch_idx,
        side,
        source_line: tree.node.source_line,
        checked: tree.node.checked,
        x,
        y,
        w: tree.w,
        h: tree.h,
        font_size: tree.font_size,
        line_height: tree.line_height,
        has_children,
        collapsed: tree.collapsed,
        hidden_count: tree.hidden_count,
        fold_dot,
    });

    if tree.children.is_empty() {
        return;
    }

    let total_children_h: f32 = tree.children.iter().map(|c| c.subtree_h).sum::<f32>()
        + V_GAP * (tree.children.len().saturating_sub(1) as f32);
    let mut cursor_y = y_center - total_children_h * 0.5;

    let (parent_x, child_x_edge) = match side {
        NodeSide::Left => (x, x - H_GAP),
        NodeSide::Right | NodeSide::Center => (x + tree.w, x + tree.w + H_GAP),
    };
    let stroke_w = if tree.node.depth == 0 {
        2.2
    } else if tree.node.depth == 1 {
        1.7
    } else {
        1.35
    };

    for child in &tree.children {
        let child_cy = cursor_y + child.subtree_h * 0.5;
        let dx = child_x_edge - parent_x;
        edges.push(LayoutEdge {
            parent_id: tree.node.id,
            child_id: child.node.id,
            x0: parent_x,
            y0: y_center,
            cx0: parent_x + dx * 0.48,
            cy0: y_center,
            cx1: child_x_edge - dx * 0.48,
            cy1: child_cy,
            x1: child_x_edge,
            y1: child_cy,
            branch_idx,
            stroke_width: stroke_w,
        });
        place_subtree(
            child,
            Some(tree.node.id),
            child_x_edge,
            child_cy,
            side,
            branch_idx,
            nodes,
            edges,
        );
        cursor_y += child.subtree_h + V_GAP;
    }
}

/// Lay out a parsed [`MindNode`] tree into exact 2D coordinates and smooth Bézier edges.
pub fn layout_markmap(
    root: &MindNode,
    collapsed: &HashSet<u64>,
    mode: MarkmapLayoutMode,
    max_depth: Option<u8>,
) -> MarkmapLayout {
    let measured = measure_tree(root, collapsed, max_depth);
    let mut nodes = Vec::new();
    let mut edges = Vec::new();

    match mode {
        MarkmapLayoutMode::Right => {
            let root_x = 0.0_f32;
            let root_cy = 0.0_f32;
            let has_children = !measured.node.children.is_empty();
            nodes.push(LayoutNode {
                id: measured.node.id,
                parent_id: None,
                label: measured.node.label.clone(),
                lines: measured.lines.clone(),
                depth: 0,
                branch_idx: 0,
                side: NodeSide::Center,
                source_line: measured.node.source_line,
                checked: measured.node.checked,
                x: root_x,
                y: root_cy - measured.h * 0.5,
                w: measured.w,
                h: measured.h,
                font_size: measured.font_size,
                line_height: measured.line_height,
                has_children,
                collapsed: measured.collapsed,
                hidden_count: measured.hidden_count,
                fold_dot: has_children.then_some((root_x + measured.w + 7.0, root_cy)),
            });

            if !measured.children.is_empty() {
                let total_h: f32 = measured.children.iter().map(|c| c.subtree_h).sum::<f32>()
                    + V_GAP * (measured.children.len().saturating_sub(1) as f32);
                let mut cursor_y = root_cy - total_h * 0.5;
                let parent_x = root_x + measured.w;
                let child_x = parent_x + H_GAP;
                for (branch_idx, child) in measured.children.iter().enumerate() {
                    let child_cy = cursor_y + child.subtree_h * 0.5;
                    let dx = child_x - parent_x;
                    edges.push(LayoutEdge {
                        parent_id: measured.node.id,
                        child_id: child.node.id,
                        x0: parent_x,
                        y0: root_cy,
                        cx0: parent_x + dx * 0.48,
                        cy0: root_cy,
                        cx1: child_x - dx * 0.48,
                        cy1: child_cy,
                        x1: child_x,
                        y1: child_cy,
                        branch_idx,
                        stroke_width: 2.2,
                    });
                    place_subtree(
                        child,
                        Some(measured.node.id),
                        child_x,
                        child_cy,
                        NodeSide::Right,
                        branch_idx,
                        &mut nodes,
                        &mut edges,
                    );
                    cursor_y += child.subtree_h + V_GAP;
                }
            }
        }
        MarkmapLayoutMode::Balanced => {
            // Distribute top-level branches evenly between right and left sides by subtree height.
            let mut right_items: Vec<(usize, &MeasuredTree<'_>)> = Vec::new();
            let mut left_items: Vec<(usize, &MeasuredTree<'_>)> = Vec::new();
            let mut right_h = 0.0_f32;
            let mut left_h = 0.0_f32;
            for (i, child) in measured.children.iter().enumerate() {
                if right_h <= left_h {
                    right_items.push((i, child));
                    right_h += child.subtree_h + V_GAP;
                } else {
                    left_items.push((i, child));
                    left_h += child.subtree_h + V_GAP;
                }
            }

            let root_x = 0.0_f32;
            let root_cy = 0.0_f32;
            let has_children = !measured.node.children.is_empty();
            nodes.push(LayoutNode {
                id: measured.node.id,
                parent_id: None,
                label: measured.node.label.clone(),
                lines: measured.lines.clone(),
                depth: 0,
                branch_idx: 0,
                side: NodeSide::Center,
                source_line: measured.node.source_line,
                checked: measured.node.checked,
                x: root_x,
                y: root_cy - measured.h * 0.5,
                w: measured.w,
                h: measured.h,
                font_size: measured.font_size,
                line_height: measured.line_height,
                has_children,
                collapsed: measured.collapsed,
                hidden_count: measured.hidden_count,
                fold_dot: None,
            });

            // Right side
            if !right_items.is_empty() {
                let total_h: f32 = right_items.iter().map(|(_, c)| c.subtree_h).sum::<f32>()
                    + V_GAP * (right_items.len().saturating_sub(1) as f32);
                let mut cursor_y = root_cy - total_h * 0.5;
                let parent_x = root_x + measured.w;
                let child_x = parent_x + H_GAP;
                for (branch_idx, child) in right_items {
                    let child_cy = cursor_y + child.subtree_h * 0.5;
                    let dx = child_x - parent_x;
                    edges.push(LayoutEdge {
                        parent_id: measured.node.id,
                        child_id: child.node.id,
                        x0: parent_x,
                        y0: root_cy,
                        cx0: parent_x + dx * 0.48,
                        cy0: root_cy,
                        cx1: child_x - dx * 0.48,
                        cy1: child_cy,
                        x1: child_x,
                        y1: child_cy,
                        branch_idx,
                        stroke_width: 2.2,
                    });
                    place_subtree(
                        child,
                        Some(measured.node.id),
                        child_x,
                        child_cy,
                        NodeSide::Right,
                        branch_idx,
                        &mut nodes,
                        &mut edges,
                    );
                    cursor_y += child.subtree_h + V_GAP;
                }
            }

            // Left side
            if !left_items.is_empty() {
                let total_h: f32 = left_items.iter().map(|(_, c)| c.subtree_h).sum::<f32>()
                    + V_GAP * (left_items.len().saturating_sub(1) as f32);
                let mut cursor_y = root_cy - total_h * 0.5;
                let parent_x = root_x;
                let child_x = parent_x - H_GAP;
                for (branch_idx, child) in left_items {
                    let child_cy = cursor_y + child.subtree_h * 0.5;
                    let dx = child_x - parent_x;
                    edges.push(LayoutEdge {
                        parent_id: measured.node.id,
                        child_id: child.node.id,
                        x0: parent_x,
                        y0: root_cy,
                        cx0: parent_x + dx * 0.48,
                        cy0: root_cy,
                        cx1: child_x - dx * 0.48,
                        cy1: child_cy,
                        x1: child_x,
                        y1: child_cy,
                        branch_idx,
                        stroke_width: 2.2,
                    });
                    place_subtree(
                        child,
                        Some(measured.node.id),
                        child_x,
                        child_cy,
                        NodeSide::Left,
                        branch_idx,
                        &mut nodes,
                        &mut edges,
                    );
                    cursor_y += child.subtree_h + V_GAP;
                }
            }
        }
    }

    // Normalize all coordinates into `[CANVAS_PAD, width - CANVAS_PAD] × [CANVAS_PAD, height - CANVAS_PAD]`.
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for n in &nodes {
        min_x = min_x.min(n.x - 16.0);
        min_y = min_y.min(n.y);
        max_x = max_x.max(n.x + n.w + 24.0);
        max_y = max_y.max(n.y + n.h);
    }
    if !min_x.is_finite() {
        min_x = 0.0;
        min_y = 0.0;
        max_x = 200.0;
        max_y = 80.0;
    }

    let shift_x = CANVAS_PAD - min_x;
    let shift_y = CANVAS_PAD - min_y;
    for n in &mut nodes {
        n.x += shift_x;
        n.y += shift_y;
        if let Some((ref mut fx, ref mut fy)) = n.fold_dot {
            *fx += shift_x;
            *fy += shift_y;
        }
    }
    for e in &mut edges {
        e.x0 += shift_x;
        e.y0 += shift_y;
        e.cx0 += shift_x;
        e.cy0 += shift_y;
        e.cx1 += shift_x;
        e.cy1 += shift_y;
        e.x1 += shift_x;
        e.y1 += shift_y;
    }

    MarkmapLayout {
        width: (max_x - min_x + CANVAS_PAD * 2.0).max(240.0),
        height: (max_y - min_y + CANVAS_PAD * 2.0).max(120.0),
        nodes,
        edges,
        total_nodes: root.total_nodes(),
    }
}

fn hex_color(c: u32) -> String {
    format!("#{:06x}", c & 0x00FF_FFFF)
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Render a [`MarkmapLayout`] to a clean, self-contained, XSS-safe vector SVG string
/// using the default [`MarkmapStyle::Cards`] preset.
pub fn render_markmap_svg(layout: &MarkmapLayout, palette: MarkmapPalette) -> String {
    render_markmap_svg_with_style(layout, palette, MarkmapStyle::Cards)
}

/// Render a [`MarkmapLayout`] to a clean, self-contained, XSS-safe vector SVG string
/// using the selected [`MarkmapStyle`] preset.
pub fn render_markmap_svg_with_style(
    layout: &MarkmapLayout,
    palette: MarkmapPalette,
    style: MarkmapStyle,
) -> String {
    use std::fmt::Write as _;

    let mut settled = layout.clone();
    settled.recompute_edges_for_style(style);

    let mut svg = String::with_capacity(4096);
    let w = settled.width.ceil() as u32;
    let h = settled.height.ceil() as u32;
    let bg_hex = hex_color(palette.bg);
    let surface_hex = hex_color(palette.surface);
    let ink_hex = hex_color(palette.ink);
    let edge_hex = hex_color(palette.edge);
    let accent_hex = hex_color(palette.accent);
    let muted_hex = hex_color(palette.muted);

    let _ = writeln!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {w} {h}\" width=\"{w}\" height=\"{h}\" role=\"img\" aria-label=\"Markmap\">"
    );
    svg.push_str(
        "<style>text{font-family:-apple-system,BlinkMacSystemFont,\"Segoe UI\",\"PingFang SC\",\"Microsoft YaHei\",sans-serif;}</style>\n",
    );
    let _ = writeln!(
        svg,
        "<rect x=\"0\" y=\"0\" width=\"{w}\" height=\"{h}\" rx=\"10\" fill=\"{bg_hex}\" />"
    );

    let id_to_node: std::collections::HashMap<u64, &LayoutNode> =
        settled.nodes.iter().map(|n| (n.id, n)).collect();

    // 1. Branch connectors
    for e in &settled.edges {
        let col = match style {
            MarkmapStyle::Underline => {
                if let Some(child) = id_to_node.get(&e.child_id) {
                    hex_color(palette.underline_color(child.id, child.branch_idx, child.depth))
                } else {
                    hex_color(palette.branch_color(e.branch_idx))
                }
            }
            MarkmapStyle::Elbow => muted_hex.clone(),
            MarkmapStyle::Cards | MarkmapStyle::Pills => {
                hex_color(palette.branch_color(e.branch_idx))
            }
        };
        let stroke_w = match style {
            MarkmapStyle::Underline => (e.stroke_width * 0.95).clamp(1.4, 2.2),
            MarkmapStyle::Elbow => 1.5,
            _ => e.stroke_width,
        };
        if style == MarkmapStyle::Elbow {
            if let (Some(p), Some(c)) = (id_to_node.get(&e.parent_id), id_to_node.get(&e.child_id))
            {
                let h_overlap = p.x < c.x + c.w + 10.0 && c.x < p.x + p.w + 10.0;
                if h_overlap {
                    let pmx = p.x + p.w * 0.5;
                    let cmx = c.x + c.w * 0.5;
                    let (sy, ey) = if c.y + c.h * 0.5 < p.y + p.h * 0.5 {
                        (p.y, c.y + c.h)
                    } else {
                        (p.y + p.h, c.y)
                    };
                    let my = (sy + ey) * 0.5;
                    let _ = writeln!(
                        svg,
                        "<path d=\"M {pmx:.1} {sy:.1} L {pmx:.1} {my:.1} L {cmx:.1} {my:.1} L {cmx:.1} {ey:.1}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"{stroke_w:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"0.72\" />"
                    );
                } else {
                    let dir = if e.x1 >= e.x0 { 1.0 } else { -1.0 };
                    let trunk = 22.0_f32.min((e.x1 - e.x0).abs() * 0.5);
                    let mid_x = e.x0 + trunk * dir;
                    let _ = writeln!(
                        svg,
                        "<path d=\"M {:.1} {:.1} L {mid_x:.1} {:.1} L {mid_x:.1} {:.1} L {:.1} {:.1}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"{stroke_w:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"0.72\" />",
                        e.x0, e.y0, e.y0, e.y1, e.x1, e.y1
                    );
                }
            } else {
                let mid_x = (e.x0 + e.x1) * 0.5;
                let _ = writeln!(
                    svg,
                    "<path d=\"M {:.1} {:.1} L {mid_x:.1} {:.1} L {mid_x:.1} {:.1} L {:.1} {:.1}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"{stroke_w:.2}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" opacity=\"0.72\" />",
                    e.x0, e.y0, e.y0, e.y1, e.x1, e.y1
                );
            }
        } else {
            let _ = writeln!(
                svg,
                "<path d=\"M {:.1} {:.1} C {:.1} {:.1}, {:.1} {:.1}, {:.1} {:.1}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"{stroke_w:.2}\" stroke-linecap=\"round\" opacity=\"0.85\" />",
                e.x0, e.y0, e.cx0, e.cy0, e.cx1, e.cy1, e.x1, e.y1
            );
        }
    }

    // 2. Nodes
    for n in &settled.nodes {
        let branch_rgb = match style {
            MarkmapStyle::Underline => palette.underline_color(n.id, n.branch_idx, n.depth),
            _ => palette.branch_color(n.branch_idx),
        };
        let branch_col = hex_color(branch_rgb);
        match style {
            MarkmapStyle::Underline => {
                let uy = n.y + n.h - 1.0;
                let sw = if n.depth == 0 {
                    2.1
                } else if n.depth == 1 {
                    1.7
                } else {
                    1.45
                };
                let _ = writeln!(
                    svg,
                    "<line x1=\"{:.1}\" y1=\"{uy:.1}\" x2=\"{:.1}\" y2=\"{uy:.1}\" stroke=\"{branch_col}\" stroke-width=\"{sw:.2}\" stroke-linecap=\"round\" />",
                    n.x,
                    n.x + n.w
                );
            }
            MarkmapStyle::Pills => {
                let rx = if n.lines.len() == 1 {
                    (n.h * 0.5).min(18.0)
                } else {
                    12.0
                };
                if n.depth == 0 {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"{rx:.1}\" fill=\"{accent_hex}\" />",
                        n.x, n.y, n.w, n.h
                    );
                } else {
                    let fill_op = if palette.dark { "0.22" } else { "0.13" };
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"{rx:.1}\" fill=\"{branch_col}\" fill-opacity=\"{fill_op}\" stroke=\"{branch_col}\" stroke-width=\"1.2\" />",
                        n.x, n.y, n.w, n.h
                    );
                }
            }
            MarkmapStyle::Elbow => {
                if n.depth == 0 {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"6\" fill=\"{accent_hex}\" />",
                        n.x, n.y, n.w, n.h
                    );
                } else {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"5\" fill=\"{surface_hex}\" stroke=\"{edge_hex}\" stroke-width=\"1.1\" />",
                        n.x, n.y, n.w, n.h
                    );
                }
            }
            MarkmapStyle::Cards => match n.depth {
                0 => {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"10\" fill=\"{accent_hex}\" />",
                        n.x, n.y, n.w, n.h
                    );
                }
                1 => {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"8\" fill=\"{surface_hex}\" stroke=\"{branch_col}\" stroke-width=\"1.4\" />",
                        n.x, n.y, n.w, n.h
                    );
                }
                _ => {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" rx=\"6\" fill=\"{surface_hex}\" stroke=\"{edge_hex}\" stroke-width=\"1\" />",
                        n.x, n.y, n.w, n.h
                    );
                    let bar_x = if n.side == NodeSide::Left {
                        n.x + n.w - 3.0
                    } else {
                        n.x
                    };
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"3\" height=\"{:.1}\" rx=\"1.5\" fill=\"{branch_col}\" />",
                        bar_x,
                        n.y + 4.0,
                        (n.h - 8.0).max(4.0)
                    );
                }
            },
        }

        let (_, _, pad_x, pad_y, _) = node_style_metrics(n.depth);
        let text_fill = if n.depth == 0 && style != MarkmapStyle::Underline {
            "#ffffff"
        } else {
            &ink_hex
        };
        let weight = if n.depth <= 1 { "600" } else { "400" };
        let mut text_x = n.x + pad_x;

        if let Some(done) = n.checked {
            let cy = n.y + n.h * 0.5;
            let cx = text_x + 5.0;
            if done {
                let _ = writeln!(
                    svg,
                    "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"5.5\" fill=\"{branch_col}\" /><path d=\"M {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1}\" fill=\"none\" stroke=\"#ffffff\" stroke-width=\"1.4\" stroke-linecap=\"round\" stroke-linejoin=\"round\" />",
                    cx - 2.4,
                    cy + 0.1,
                    cx - 0.6,
                    cy + 2.0,
                    cx + 2.7,
                    cy - 2.1
                );
            } else {
                let _ = writeln!(
                    svg,
                    "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"5\" fill=\"none\" stroke=\"{branch_col}\" stroke-width=\"1.3\" />"
                );
            }
            text_x += 16.0;
        }

        for (i, line) in n.lines.iter().enumerate() {
            let baseline_y = n.y + pad_y + (i as f32) * n.line_height + n.font_size * 0.88;
            let _ = writeln!(
                svg,
                "<text x=\"{text_x:.1}\" y=\"{baseline_y:.1}\" font-size=\"{:.1}\" font-weight=\"{weight}\" fill=\"{text_fill}\">{}</text>",
                n.font_size,
                escape_xml(line)
            );
        }

        if let Some((fx, fy)) = n.fold_dot {
            if n.collapsed {
                let _ = writeln!(
                    svg,
                    "<circle cx=\"{fx:.1}\" cy=\"{fy:.1}\" r=\"7.5\" fill=\"{branch_col}\" /><text x=\"{fx:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-size=\"9.5\" font-weight=\"600\" fill=\"#ffffff\">{}</text>",
                    fy + 3.2,
                    n.hidden_count.min(99)
                );
            } else if style == MarkmapStyle::Underline {
                let _ = writeln!(
                    svg,
                    "<circle cx=\"{fx:.1}\" cy=\"{fy:.1}\" r=\"4.5\" fill=\"{bg_hex}\" stroke=\"{branch_col}\" stroke-width=\"1.6\" />"
                );
            }
        }
    }

    svg.push_str("</svg>\n");
    svg
}

/// Convenience helper: parse + lay out + render Markdown directly to SVG (for exports & previews).
pub fn render_markmap_markdown_svg(
    markdown: &str,
    fallback_title: &str,
    mode: MarkmapLayoutMode,
    palette: MarkmapPalette,
) -> String {
    let tree = parse_markmap_tree(markdown, fallback_title);
    let layout = layout_markmap(&tree, &HashSet::new(), mode, None);
    render_markmap_svg(&layout, palette)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_nested_lists_and_task_items() {
        let md = "# MarkVerse\n\n## Core\n- Rust & GPUI\n  - Zero WebView\n  - 16 Themes\n- [x] Export DOCX\n- [ ] Markmap\n\n## AI\n### Local CLI\n- Claude Code\n- Antigravity\n";
        let root = parse_markmap_tree(md, "Fallback");
        assert_eq!(root.label, "MarkVerse");
        assert_eq!(root.depth, 0);
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].label, "Core");
        assert_eq!(root.children[0].children.len(), 3);
        assert_eq!(root.children[0].children[0].children.len(), 2);
        assert_eq!(root.children[0].children[1].checked, Some(true));
        assert_eq!(root.children[0].children[2].checked, Some(false));
        assert_eq!(root.children[1].label, "AI");
        assert_eq!(root.children[1].children[0].label, "Local CLI");
        assert_eq!(root.children[1].children[0].children.len(), 2);
    }

    #[test]
    fn layout_supports_right_balanced_and_collapse() {
        let md = "# Root\n## A\n- A1\n- A2\n## B\n- B1\n## C\n- C1\n";
        let root = parse_markmap_tree(md, "Root");

        let right = layout_markmap(&root, &HashSet::new(), MarkmapLayoutMode::Right, None);
        assert_eq!(right.nodes.len(), 8);
        assert_eq!(right.edges.len(), 7);
        assert!(right.width > 200.0 && right.height > 100.0);

        let balanced = layout_markmap(&root, &HashSet::new(), MarkmapLayoutMode::Balanced, None);
        assert_eq!(balanced.nodes.len(), 8);
        assert!(balanced.nodes.iter().any(|n| n.side == NodeSide::Left));
        assert!(balanced.nodes.iter().any(|n| n.side == NodeSide::Right));

        let mut collapsed = HashSet::new();
        collapsed.insert(root.children[0].id);
        let folded = layout_markmap(&root, &collapsed, MarkmapLayoutMode::Right, None);
        assert_eq!(folded.nodes.len(), 6);
        let node_a = folded.nodes.iter().find(|n| n.label == "A").unwrap();
        assert!(node_a.collapsed);
        assert_eq!(node_a.hidden_count, 2);
    }

    #[test]
    fn renders_safe_svg_escaping_xml_and_cjk() {
        let md = "# 项目规划 `<tag>` & <script>alert(1)</script>\n## 第一阶段\n- 支持中文自动换行测试超长节点文本不重叠\n";
        let svg = render_markmap_markdown_svg(
            md,
            "Doc",
            MarkmapLayoutMode::Right,
            MarkmapPalette::default(),
        );
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("&lt;tag&gt;"));
        assert!(svg.contains("&amp;"));
        assert!(!svg.contains("<script>"));
        assert!(svg.contains("第一阶段"));
    }

    #[test]
    fn smart_offsets_couple_subtrees_avoid_overlap_and_reroute_edges() {
        let md = "# Root\n## BranchA\n- LeafA1\n- LeafA2\n## BranchB\n- LeafB1\n";
        let root = parse_markmap_tree(md, "Root");
        let base = layout_markmap(&root, &HashSet::new(), MarkmapLayoutMode::Right, None);

        let a_id = root.children[0].id;
        let a1_id = root.children[0].children[0].id;
        let b_id = root.children[1].id;

        let base_a = base.nodes.iter().find(|n| n.id == a_id).unwrap();
        let base_a1 = base.nodes.iter().find(|n| n.id == a1_id).unwrap();
        let base_b = base.nodes.iter().find(|n| n.id == b_id).unwrap();

        // 1. Drag BranchA downward right onto BranchB's position.
        let mut offsets = std::collections::HashMap::new();
        let dy = base_b.y - base_a.y;
        offsets.insert(a_id, (40.0, dy));
        let adjusted = base.with_node_offsets(&offsets);

        let adj_a = adjusted.nodes.iter().find(|n| n.id == a_id).unwrap();
        let adj_a1 = adjusted.nodes.iter().find(|n| n.id == a1_id).unwrap();
        let adj_b = adjusted.nodes.iter().find(|n| n.id == b_id).unwrap();

        // Subtree coupling: LeafA1 moved horizontally with BranchA.
        assert!((adj_a1.x - (base_a1.x + 40.0)).abs() < 0.01);
        // Anti-overlap: BranchA subtree and BranchB subtree do not collide vertically.
        let a_bottom = adj_a.y + adj_a.h;
        let b_bottom = adj_b.y + adj_b.h;
        assert!(
            adj_b.y >= a_bottom + V_GAP - 0.5 || adj_a.y >= b_bottom + V_GAP - 0.5,
            "BranchA ({}..{}) and BranchB ({}..{}) should not overlap",
            adj_a.y,
            a_bottom,
            adj_b.y,
            b_bottom
        );

        // 2. Drag BranchB far to the left of Root: edge should attach to Root's left face
        //    and BranchB's right face.
        let mut left_offsets = std::collections::HashMap::new();
        left_offsets.insert(b_id, (-600.0, 0.0));
        let left_layout = base.with_node_offsets(&left_offsets);
        let root_node = left_layout.nodes.iter().find(|n| n.id == root.id).unwrap();
        let left_b = left_layout.nodes.iter().find(|n| n.id == b_id).unwrap();
        let edge_b = left_layout
            .edges
            .iter()
            .find(|e| e.child_id == b_id)
            .unwrap();
        assert!((edge_b.x0 - root_node.x).abs() < 0.01);
        assert!((edge_b.x1 - (left_b.x + left_b.w)).abs() < 0.01);
    }
}
