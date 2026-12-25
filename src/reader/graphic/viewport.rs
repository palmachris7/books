//! Viewport geometry, continuous scroll layout, fit modes, dual-page spreads,
//! rotation, and exact page-point ↔ screen-pixel coordinate transforms.

use mupdf::{Matrix, Point, Rect};

pub const PAGE_GAP_PX: f32 = 14.0;
pub const DUAL_GAP_PX: f32 = 18.0;
pub const KITTY_MAX_DIM: f32 = 8192.0;
pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
    FitWidth,
    FitPage,
    Manual,
}

impl FitMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::FitWidth => "Width",
            Self::FitPage => "Page",
            Self::Manual => "Manual",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageLayout {
    Single,
    Dual { cover_first: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub fn cw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg90,
            Self::Deg90 => Self::Deg180,
            Self::Deg180 => Self::Deg270,
            Self::Deg270 => Self::Deg0,
        }
    }

    pub fn ccw(self) -> Self {
        match self {
            Self::Deg0 => Self::Deg270,
            Self::Deg90 => Self::Deg0,
            Self::Deg180 => Self::Deg90,
            Self::Deg270 => Self::Deg180,
        }
    }

    pub fn rotate_steps(self, degrees: i16) -> Self {
        let steps = (degrees.rem_euclid(360)) / 90;
        let mut r = self;
        for _ in 0..steps {
            r = r.cw();
        }
        r
    }

    pub fn degrees(self) -> f32 {
        match self {
            Self::Deg0 => 0.0,
            Self::Deg90 => 90.0,
            Self::Deg180 => 180.0,
            Self::Deg270 => 270.0,
        }
    }

    pub fn swaps_axes(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSize {
    pub width_pt: f32,
    pub height_pt: f32,
}

impl PageSize {
    pub fn rotated(self, rotation: Rotation) -> (f32, f32) {
        let w = self.width_pt.max(1.0);
        let h = self.height_pt.max(1.0);
        if rotation.swaps_axes() {
            (h, w)
        } else {
            (w, h)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PagePlacementGeom {
    pub page: usize,
    pub doc_x: f32,
    pub doc_y: f32,
    pub width_px: u32,
    pub height_px: u32,
    pub scale: f32,
    pub row_width_px: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleSlice {
    pub page: usize,
    pub dest_col: u16,
    pub dest_row: u16,
    pub dest_cols: u16,
    pub dest_rows: u16,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub screen_x_px: f32,
    pub screen_y_px: f32,
    pub scale: f32,
}

pub struct Viewport {
    pub page_sizes: Vec<PageSize>,
    pub fit_mode: FitMode,
    pub layout: PageLayout,
    pub rotation: Rotation,
    pub zoom: f32,
    pub scroll_y: f32,
    pub pan_x: f32,
    pub viewport_w_px: u32,
    pub viewport_h_px: u32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: u16,
    pub rows: u16,
    pub geoms: Vec<PagePlacementGeom>,
    pub total_height_px: f32,
    pub max_row_width_px: f32,
    spreads: Vec<Vec<usize>>,
}

impl Viewport {
    pub fn new(page_sizes: Vec<PageSize>) -> Self {
        Self {
            page_sizes,
            fit_mode: FitMode::FitWidth,
            layout: PageLayout::Single,
            rotation: Rotation::Deg0,
            zoom: 1.0,
            scroll_y: 0.0,
            pan_x: 0.0,
            viewport_w_px: 1200,
            viewport_h_px: 800,
            cell_w: 10.0,
            cell_h: 20.0,
            cols: 120,
            rows: 41,
            geoms: Vec::new(),
            total_height_px: 0.0,
            max_row_width_px: 0.0,
            spreads: Vec::new(),
        }
    }

    pub fn set_terminal_metrics(
        &mut self,
        window_w_px: u32,
        window_h_px: u32,
        cols: u16,
        rows: u16,
    ) {
        self.cols = cols.max(1);
        self.rows = rows.max(2);
        self.cell_w = (window_w_px as f32 / self.cols as f32).max(1.0);
        self.cell_h = (window_h_px as f32 / self.rows as f32).max(1.0);
        self.viewport_w_px = window_w_px.max(1);
        // Reserve the bottom row for the status bar / prompt.
        self.viewport_h_px = (((self.rows - 1) as f32 * self.cell_h).floor() as u32).max(1);
        self.recompute_layout();
    }

    pub fn content_rows(&self) -> u16 {
        self.rows.saturating_sub(1).max(1)
    }

    pub fn set_page_sizes(&mut self, page_sizes: Vec<PageSize>) {
        self.page_sizes = page_sizes;
        self.recompute_layout();
    }

    pub fn recompute_layout(&mut self) {
        self.geoms.clear();
        self.spreads.clear();
        if self.page_sizes.is_empty() {
            self.total_height_px = 0.0;
            self.max_row_width_px = 0.0;
            self.scroll_y = 0.0;
            self.pan_x = 0.0;
            return;
        }

        // Group pages into spread rows.
        let n = self.page_sizes.len();
        match self.layout {
            PageLayout::Single => {
                for p in 0..n {
                    self.spreads.push(vec![p]);
                }
            }
            PageLayout::Dual { cover_first } => {
                let mut i = 0;
                if cover_first && n > 0 {
                    self.spreads.push(vec![0]);
                    i = 1;
                }
                while i < n {
                    if i + 1 < n {
                        self.spreads.push(vec![i, i + 1]);
                    } else {
                        self.spreads.push(vec![i]);
                    }
                    i += 2;
                }
            }
        }

        let vw = self.viewport_w_px.max(1) as f32;
        let vh = self.viewport_h_px.max(1) as f32;
        let is_dual = matches!(self.layout, PageLayout::Dual { .. });
        let slot_w = if is_dual {
            ((vw - DUAL_GAP_PX) * 0.98 / 2.0).max(1.0)
        } else {
            (vw * 0.98).max(1.0)
        };

        let mut geoms = vec![
            PagePlacementGeom {
                page: 0,
                doc_x: 0.0,
                doc_y: 0.0,
                width_px: 1,
                height_px: 1,
                scale: 1.0,
                row_width_px: 1.0,
            };
            n
        ];
        let mut cursor_y = 0.0_f32;
        let mut max_row_width = 0.0_f32;

        // First compute scaled sizes per spread.
        let mut spread_rows: Vec<(Vec<(usize, u32, u32, f32)>, f32, f32)> =
            Vec::with_capacity(self.spreads.len());
        for spread in &self.spreads {
            let mut items = Vec::with_capacity(spread.len());
            let mut row_w = 0.0_f32;
            let mut row_h = 0.0_f32;
            for (idx, &p) in spread.iter().enumerate() {
                let (rw, rh) = self.page_sizes[p].rotated(self.rotation);
                let fit_w_scale = slot_w / rw;
                let fit_p_scale = (slot_w / rw).min(vh / rh);
                let mut scale = match self.fit_mode {
                    FitMode::FitWidth => fit_w_scale,
                    FitMode::FitPage => fit_p_scale,
                    FitMode::Manual => fit_w_scale * self.zoom.clamp(MIN_ZOOM, MAX_ZOOM),
                };
                let max_dim = (rw * scale).max(rh * scale);
                if max_dim > KITTY_MAX_DIM {
                    scale *= KITTY_MAX_DIM / max_dim;
                }
                scale = scale.max(0.05);
                let w_px = (rw * scale).round().max(1.0) as u32;
                let h_px = (rh * scale).round().max(1.0) as u32;
                if idx > 0 {
                    row_w += DUAL_GAP_PX;
                }
                row_w += w_px as f32;
                row_h = row_h.max(h_px as f32);
                items.push((p, w_px, h_px, scale));
            }
            max_row_width = max_row_width.max(row_w);
            spread_rows.push((items, row_w, row_h));
        }

        let virtual_w = max_row_width.max(vw);
        for (row_idx, (items, row_w, row_h)) in spread_rows.into_iter().enumerate() {
            if row_idx > 0 {
                cursor_y += PAGE_GAP_PX;
            }
            let mut x = ((virtual_w - row_w) / 2.0).max(0.0);
            for (idx, (p, w_px, h_px, scale)) in items.into_iter().enumerate() {
                if idx > 0 {
                    x += DUAL_GAP_PX;
                }
                // Vertically center shorter page inside a spread.
                let y = cursor_y + ((row_h - h_px as f32) / 2.0).max(0.0);
                geoms[p] = PagePlacementGeom {
                    page: p,
                    doc_x: x,
                    doc_y: y,
                    width_px: w_px,
                    height_px: h_px,
                    scale,
                    row_width_px: row_w,
                };
                x += w_px as f32;
            }
            cursor_y += row_h;
        }

        self.geoms = geoms;
        self.total_height_px = cursor_y;
        self.max_row_width_px = max_row_width;
        self.clamp_scroll();
    }

    pub fn max_scroll_y(&self) -> f32 {
        (self.total_height_px - self.viewport_h_px as f32).max(0.0)
    }

    pub fn max_pan_x(&self) -> f32 {
        (self.max_row_width_px - self.viewport_w_px as f32).max(0.0)
    }

    pub fn clamp_scroll(&mut self) {
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y());
        self.pan_x = self.pan_x.clamp(0.0, self.max_pan_x());
    }

    pub fn scroll_by(&mut self, delta_y_px: f32) {
        self.scroll_y += delta_y_px;
        self.clamp_scroll();
    }

    pub fn pan_by(&mut self, delta_x_px: f32) -> bool {
        let max_pan = self.max_pan_x();
        if max_pan <= 0.5 {
            return false;
        }
        self.pan_x = (self.pan_x + delta_x_px).clamp(0.0, max_pan);
        true
    }

    pub fn current_page(&self) -> usize {
        if self.geoms.is_empty() {
            return 0;
        }
        let probe_y = self.scroll_y + (self.viewport_h_px as f32 * 0.2).min(120.0);
        // Find the first page whose bottom is past probe_y.
        for geom in &self.geoms {
            if geom.doc_y + geom.height_px as f32 >= probe_y {
                return geom.page;
            }
        }
        self.geoms.len() - 1
    }

    pub fn display_zoom_percent(&self) -> u16 {
        let page = self.current_page();
        let Some(geom) = self.geoms.get(page) else {
            return 100;
        };
        let (rw, _) = self.page_sizes[page].rotated(self.rotation);
        let vw = self.viewport_w_px.max(1) as f32;
        let slot_w = if matches!(self.layout, PageLayout::Dual { .. }) {
            ((vw - DUAL_GAP_PX) * 0.98 / 2.0).max(1.0)
        } else {
            (vw * 0.98).max(1.0)
        };
        let base = slot_w / rw;
        if base <= 0.0 {
            100
        } else {
            ((geom.scale / base) * 100.0).round().clamp(10.0, 999.0) as u16
        }
    }

    pub fn capture_anchor(&self) -> (usize, f32) {
        let page = self.current_page();
        let Some(geom) = self.geoms.get(page) else {
            return (0, 0.0);
        };
        let frac = ((self.scroll_y - geom.doc_y) / geom.height_px.max(1) as f32).clamp(0.0, 1.0);
        (page, frac)
    }

    pub fn restore_anchor(&mut self, page: usize, frac: f32) {
        let Some(geom) = self.geoms.get(page.min(self.geoms.len().saturating_sub(1))) else {
            return;
        };
        self.scroll_y = geom.doc_y + frac.clamp(0.0, 1.0) * geom.height_px as f32;
        self.clamp_scroll();
    }

    pub fn jump_to_page(&mut self, page: usize) {
        self.restore_anchor(page, 0.0);
    }

    pub fn spread_index_of(&self, page: usize) -> usize {
        self.spreads
            .iter()
            .position(|spread| spread.contains(&page))
            .unwrap_or(0)
    }

    pub fn next_page(&mut self) {
        if self.spreads.is_empty() {
            return;
        }
        let cur = self.spread_index_of(self.current_page());
        let next = (cur + 1).min(self.spreads.len() - 1);
        self.jump_to_page(self.spreads[next][0]);
    }

    pub fn prev_page(&mut self) {
        if self.spreads.is_empty() {
            return;
        }
        let cur = self.spread_index_of(self.current_page());
        let prev = cur.saturating_sub(1);
        self.jump_to_page(self.spreads[prev][0]);
    }

    /// Switches into manual zoom starting seamlessly from the current visual scale.
    pub fn zoom_by(&mut self, multiplier: f32) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        let current_zoom = self.current_effective_zoom();
        self.fit_mode = FitMode::Manual;
        self.zoom = (current_zoom * multiplier).clamp(MIN_ZOOM, MAX_ZOOM);
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.fit_mode = FitMode::Manual;
        self.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn set_fit_mode(&mut self, mode: FitMode) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.fit_mode = mode;
        if mode != FitMode::Manual {
            self.zoom = 1.0;
            self.pan_x = 0.0;
        }
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn toggle_dual(&mut self) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.layout = match self.layout {
            PageLayout::Single => PageLayout::Dual { cover_first: false },
            PageLayout::Dual { .. } => PageLayout::Single,
        };
        self.pan_x = 0.0;
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn toggle_cover_first(&mut self) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.layout = match self.layout {
            PageLayout::Single => PageLayout::Dual { cover_first: true },
            PageLayout::Dual { cover_first } => PageLayout::Dual {
                cover_first: !cover_first,
            },
        };
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn rotate_cw(&mut self) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.rotation = self.rotation.cw();
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn rotate_ccw(&mut self) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.rotation = self.rotation.ccw();
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    pub fn rotate_by(&mut self, degrees: i16) {
        let (anchor_page, anchor_frac) = self.capture_anchor();
        self.rotation = self.rotation.rotate_steps(degrees);
        self.recompute_layout();
        self.restore_anchor(anchor_page, anchor_frac);
    }

    fn current_effective_zoom(&self) -> f32 {
        let page = self.current_page();
        let Some(geom) = self.geoms.get(page) else {
            return self.zoom;
        };
        let (rw, _) = self.page_sizes[page].rotated(self.rotation);
        let vw = self.viewport_w_px.max(1) as f32;
        let slot_w = if matches!(self.layout, PageLayout::Dual { .. }) {
            ((vw - DUAL_GAP_PX) * 0.98 / 2.0).max(1.0)
        } else {
            (vw * 0.98).max(1.0)
        };
        let base = slot_w / rw;
        if base > 0.0 {
            (geom.scale / base).clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            1.0
        }
    }

    pub fn visible_slices(&self) -> Vec<VisibleSlice> {
        let mut slices = Vec::new();
        let vw = self.viewport_w_px as f32;
        let vh = self.viewport_h_px as f32;
        let content_rows = self.content_rows();
        let virtual_w = self.max_row_width_px.max(vw);
        let view_x0 = if virtual_w > vw { self.pan_x } else { 0.0 };
        let view_x1 = view_x0 + vw;
        let view_y0 = self.scroll_y;
        let view_y1 = view_y0 + vh;

        for geom in &self.geoms {
            let pg_y0 = geom.doc_y;
            let pg_y1 = geom.doc_y + geom.height_px as f32;
            if pg_y1 <= view_y0 || pg_y0 >= view_y1 {
                continue;
            }
            let pg_x0 = geom.doc_x;
            let pg_x1 = geom.doc_x + geom.width_px as f32;
            if pg_x1 <= view_x0 || pg_x0 >= view_x1 {
                continue;
            }

            let vis_x0 = pg_x0.max(view_x0);
            let vis_x1 = pg_x1.min(view_x1);
            let vis_y0 = pg_y0.max(view_y0);
            let vis_y1 = pg_y1.min(view_y1);

            let src_x = ((vis_x0 - pg_x0).floor().max(0.0) as u32).min(geom.width_px);
            let src_y = ((vis_y0 - pg_y0).floor().max(0.0) as u32).min(geom.height_px);
            let src_x1 = ((vis_x1 - pg_x0).ceil().max(0.0) as u32).min(geom.width_px);
            let src_y1 = ((vis_y1 - pg_y0).ceil().max(0.0) as u32).min(geom.height_px);
            let src_w = src_x1.saturating_sub(src_x);
            let src_h = src_y1.saturating_sub(src_y);
            if src_w == 0 || src_h == 0 {
                continue;
            }

            let screen_x_px = vis_x0 - view_x0;
            let screen_y_px = vis_y0 - view_y0;
            let dest_col = (screen_x_px / self.cell_w)
                .floor()
                .max(0.0)
                .min(self.cols.saturating_sub(1) as f32) as u16;
            let dest_row = (screen_y_px / self.cell_h)
                .floor()
                .max(0.0)
                .min(content_rows.saturating_sub(1) as f32) as u16;
            let dest_cols = ((src_w as f32 / self.cell_w).round().max(1.0) as u16)
                .min(self.cols.saturating_sub(dest_col))
                .max(1);
            let dest_rows = ((src_h as f32 / self.cell_h).round().max(1.0) as u16)
                .min(content_rows.saturating_sub(dest_row))
                .max(1);

            slices.push(VisibleSlice {
                page: geom.page,
                dest_col,
                dest_row,
                dest_cols,
                dest_rows,
                src_x,
                src_y,
                src_w,
                src_h,
                screen_x_px,
                screen_y_px,
                scale: geom.scale,
            });
        }

        slices
    }
}

pub fn page_ctm(scale: f32, rotation: Rotation) -> Matrix {
    let mut m = Matrix::new_rotate(rotation.degrees());
    m.concat(Matrix::new_scale(scale, scale));
    m
}

pub fn page_pt_to_img_px(pt: (f32, f32), ctm: &Matrix, origin: (i32, i32)) -> (f32, f32) {
    let (tx, ty) = ctm.transform_xy(pt.0, pt.1);
    (tx - origin.0 as f32, ty - origin.1 as f32)
}

pub fn img_px_to_page_pt(px: (f32, f32), ctm: &Matrix, origin: (i32, i32)) -> Option<(f32, f32)> {
    let inv = ctm.invert()?;
    Some(inv.transform_xy(px.0 + origin.0 as f32, px.1 + origin.1 as f32))
}

pub fn page_rect_to_viewport_rect(
    slice: &VisibleSlice,
    pt_rect: Rect,
    ctm: &Matrix,
    origin: (i32, i32),
) -> Option<Rect> {
    let corners = [
        (pt_rect.x0, pt_rect.y0),
        (pt_rect.x1, pt_rect.y0),
        (pt_rect.x0, pt_rect.y1),
        (pt_rect.x1, pt_rect.y1),
    ];
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    for corner in corners {
        let (px, py) = page_pt_to_img_px(corner, ctm, origin);
        x0 = x0.min(px);
        y0 = y0.min(py);
        x1 = x1.max(px);
        y1 = y1.max(py);
    }

    let sx0 = slice.src_x as f32;
    let sy0 = slice.src_y as f32;
    let sx1 = sx0 + slice.src_w as f32;
    let sy1 = sy0 + slice.src_h as f32;

    let ix0 = x0.max(sx0);
    let iy0 = y0.max(sy0);
    let ix1 = x1.min(sx1);
    let iy1 = y1.min(sy1);
    if ix0 >= ix1 || iy0 >= iy1 {
        return None;
    }

    Some(Rect::new(
        slice.screen_x_px + (ix0 - sx0),
        slice.screen_y_px + (iy0 - sy0),
        slice.screen_x_px + (ix1 - sx0),
        slice.screen_y_px + (iy1 - sy0),
    ))
}

pub fn screen_cell_to_page_pt(
    slices: &[VisibleSlice],
    col: u16,
    row: u16,
    cell_w: f32,
    cell_h: f32,
    lookup_transform: impl Fn(usize) -> Option<(Matrix, (i32, i32))>,
) -> Option<(usize, Point)> {
    let sx = (col as f32 + 0.5) * cell_w;
    let sy = (row as f32 + 0.5) * cell_h;
    for slice in slices {
        let x0 = slice.screen_x_px;
        let y0 = slice.screen_y_px;
        let x1 = x0 + slice.src_w as f32;
        let y1 = y0 + slice.src_h as f32;
        if sx >= x0 && sx < x1 && sy >= y0 && sy < y1 {
            let (ctm, origin) = lookup_transform(slice.page)?;
            let img_px = (
                slice.src_x as f32 + (sx - x0),
                slice.src_y as f32 + (sy - y0),
            );
            let (px, py) = img_px_to_page_pt(img_px, &ctm, origin)?;
            return Some((slice.page, Point::new(px, py)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_viewport() -> Viewport {
        let mut vp = Viewport::new(vec![
            PageSize {
                width_pt: 400.0,
                height_pt: 600.0,
            };
            4
        ]);
        vp.set_terminal_metrics(800, 620, 80, 31);
        vp
    }

    #[test]
    fn continuous_scroll_returns_two_cropped_slices_across_boundary() {
        let mut vp = sample_viewport();
        let page0_h = vp.geoms[0].height_px as f32;
        // Straddle the gap between page 0 and page 1.
        vp.scroll_y = page0_h - 100.0;
        vp.clamp_scroll();
        let slices = vp.visible_slices();
        assert_eq!(slices.len(), 2);
        assert_eq!(slices[0].page, 0);
        assert_eq!(slices[1].page, 1);
        assert!(slices[0].src_y > 0);
        assert_eq!(slices[1].src_y, 0);
        assert!(slices[1].screen_y_px > 100.0);
    }

    #[test]
    fn dual_page_and_cover_first_pair_pages_correctly() {
        let mut vp = sample_viewport();
        vp.toggle_dual();
        assert_eq!(vp.spreads, vec![vec![0, 1], vec![2, 3]]);
        vp.toggle_cover_first();
        assert_eq!(vp.spreads, vec![vec![0], vec![1, 2], vec![3]]);
    }

    #[test]
    fn zoom_pan_and_anchor_round_trip() {
        let mut vp = sample_viewport();
        vp.jump_to_page(2);
        vp.scroll_by(120.0);
        let (page_before, frac_before) = vp.capture_anchor();
        assert_eq!(page_before, 2);

        vp.set_zoom(2.0);
        assert_eq!(vp.fit_mode, FitMode::Manual);
        assert!(vp.max_pan_x() > 0.0);
        assert!(vp.pan_by(5000.0));
        assert!((vp.pan_x - vp.max_pan_x()).abs() < 0.01);

        let (page_after, frac_after) = vp.capture_anchor();
        assert_eq!(page_after, page_before);
        assert!((frac_after - frac_before).abs() < 0.02);
    }

    #[test]
    fn fit_page_fits_entire_page_vertically() {
        let mut vp = sample_viewport();
        vp.set_fit_mode(FitMode::FitPage);
        assert!(vp.geoms[0].height_px <= vp.viewport_h_px + 1);
        assert!(vp.geoms[0].width_px <= vp.viewport_w_px + 1);
    }

    #[test]
    fn page_pt_round_trips_under_all_rotations_and_nonzero_origin() {
        let origin = (-120, 45);
        let pt = (123.5, 246.25);
        for rot in [
            Rotation::Deg0,
            Rotation::Deg90,
            Rotation::Deg180,
            Rotation::Deg270,
        ] {
            let ctm = page_ctm(1.75, rot);
            let px = page_pt_to_img_px(pt, &ctm, origin);
            let back = img_px_to_page_pt(px, &ctm, origin).expect("invertible");
            assert!((back.0 - pt.0).abs() < 0.05, "{rot:?}: {back:?} vs {pt:?}");
            assert!((back.1 - pt.1).abs() < 0.05, "{rot:?}: {back:?} vs {pt:?}");
        }
    }
}
