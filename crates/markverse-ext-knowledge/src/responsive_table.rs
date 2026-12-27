//! Pure container-width responsive table layout rules (zero GPUI dependency).
//!
//! Aligns with the adaptive morphing contract: wide multi-column tables automatically
//! morph into clean vertical stacked cards (Header + `divide-y` 1/2-column key-value
//! rows) when their own container width becomes too tight for readable columns, without
//! ever mutating underlying Markdown source bytes.

/// Minimum number of columns required before a table is eligible for stacked-card view.
/// Two-column tables are already natural key-value pairs and remain readable in grid mode.
pub const MIN_COLS_FOR_STACKED: usize = 3;

/// Minimum number of rows (1 header row + at least 1 data row) for stacked-card view.
pub const MIN_ROWS_FOR_STACKED: usize = 2;

/// Average column width (in DIP) below which horizontal multi-column grids start
/// crushing CJK prose into unreadable vertical strips.
pub const MIN_COL_WIDTH_FOR_GRID: f32 = 135.0;

/// Above this inner prose container width (in DIP), wide desktop canvases keep
/// multi-column grids for side-by-side comparison.
pub const MAX_CONTAINER_WIDTH_FOR_STACKED: f32 = 760.0;

/// Minimum container width (in DIP) to lay out short-header fields as 2-column
/// horizontal key-value rows (`label | value`). Below this width, every field
/// stacks as a single vertical column (`label` over `value`).
pub const TWO_COL_KV_MIN_WIDTH: f32 = 380.0;

/// Maximum visual header length (in CJK-em units) that fits comfortably inside the
/// left label column of a 2-column key-value row. Longer headers automatically fall
/// back to single-column vertical stacking so the value column stays generous.
pub const MAX_HEADER_UNITS_FOR_TWO_COL: f32 = 12.0;

/// Per-field vertical layout inside a stacked table card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableFieldLayout {
    /// Left muted header label + right flexible value column.
    TwoColumnKv,
    /// Stacked header label above full-width value block.
    StackedSingleColumn,
}

/// Decide whether a regular Markdown table should render in stacked-card view for
/// the given inner prose container width `avail_col` (in DIP).
pub fn should_stack_table(
    avail_col: f32,
    col_count: usize,
    row_count: usize,
    has_merged_cells: bool,
) -> bool {
    if !avail_col.is_finite() || avail_col <= 1.0 {
        return false;
    }
    if has_merged_cells || col_count < MIN_COLS_FOR_STACKED || row_count < MIN_ROWS_FOR_STACKED {
        return false;
    }
    if avail_col >= MAX_CONTAINER_WIDTH_FOR_STACKED {
        return false;
    }
    (avail_col / (col_count as f32)) < MIN_COL_WIDTH_FOR_GRID
}

/// Estimate visual single-line width in CJK-em units (ASCII ≈ 0.58, wide/CJK ≈ 1.0).
pub fn visual_text_units(text: &str) -> f32 {
    text.split('\n')
        .map(|line| {
            line.trim()
                .chars()
                .map(|c| if c.is_ascii() { 0.58 } else { 1.0 })
                .sum::<f32>()
        })
        .fold(0.0_f32, f32::max)
}

/// Normalize raw header cell text (joining line breaks and collapsing runs of
/// whitespace) into a crisp label for stacked card headers and key-value labels.
pub fn normalize_header_label(raw: &str, col_idx: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() && !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if prev_ws {
        out.pop();
    }
    if out.is_empty() {
        format!("列 {}", col_idx + 1)
    } else {
        out
    }
}

/// Choose between 2-column key-value layout and pure 1-column vertical stacking
/// for an individual field row inside a stacked card.
pub fn field_layout_for_header(avail_col: f32, header_label: &str) -> TableFieldLayout {
    if !avail_col.is_finite() || avail_col < TWO_COL_KV_MIN_WIDTH {
        return TableFieldLayout::StackedSingleColumn;
    }
    if visual_text_units(header_label) > MAX_HEADER_UNITS_FOR_TWO_COL {
        TableFieldLayout::StackedSingleColumn
    } else {
        TableFieldLayout::TwoColumnKv
    }
}

/// Compute a clean bounded width (in DIP) for the left label column in `TwoColumnKv` mode.
pub fn kv_label_column_width(avail_col: f32) -> f32 {
    if !avail_col.is_finite() {
        return 92.0;
    }
    (avail_col * 0.30).clamp(92.0, 138.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacked_threshold_tracks_container_width_and_column_count() {
        // Default 520px drawer (~398px inner prose width): 3/4/5/6-col tables stack; 2-col stays grid.
        assert!(!should_stack_table(398.0, 2, 5, false));
        assert!(should_stack_table(398.0, 3, 5, false));
        assert!(should_stack_table(398.0, 5, 7, false));
        assert!(should_stack_table(398.0, 6, 6, false));

        // 560px medium width: 3-col (186px/col) stays grid; 5-col (112px/col) stacks.
        assert!(!should_stack_table(560.0, 3, 5, false));
        assert!(should_stack_table(560.0, 5, 5, false));

        // 90% expanded drawer or wide desktop canvas (>= 760px): always grid.
        assert!(!should_stack_table(760.0, 6, 6, false));
        assert!(!should_stack_table(920.0, 5, 7, false));

        // Merged cells or header-only tables never stack.
        assert!(!should_stack_table(398.0, 5, 5, true));
        assert!(!should_stack_table(398.0, 5, 1, false));
    }

    #[test]
    fn field_layout_adapts_to_container_and_long_headers() {
        // Narrow drawer (398px): short header uses 2-col KV; long finance header stacks vertically.
        assert_eq!(
            field_layout_for_header(398.0, "代表标的"),
            TableFieldLayout::TwoColumnKv
        );
        assert_eq!(
            field_layout_for_header(398.0, "四维风险（最大实亏 / MAE / 浮盈回吐 / 账户 MDD）"),
            TableFieldLayout::StackedSingleColumn
        );
        // Ultra-narrow container (< 380px) always stacks vertically.
        assert_eq!(
            field_layout_for_header(330.0, "代表标的"),
            TableFieldLayout::StackedSingleColumn
        );
    }

    #[test]
    fn normalize_header_label_collapses_newlines_and_handles_empty() {
        assert_eq!(
            normalize_header_label("笔数 / 胜率\n(均盈 / 均亏)", 2),
            "笔数 / 胜率 (均盈 / 均亏)"
        );
        assert_eq!(normalize_header_label("   \n\t ", 0), "列 1");
        assert_eq!(kv_label_column_width(f32::NAN), 92.0);
        assert_eq!(kv_label_column_width(f32::INFINITY), 92.0);
    }
}
