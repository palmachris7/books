//! Smart page recoloring for dark mode.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RecolorOptions {
    pub dark_mode: bool,
    pub invert_images: bool,
}

impl RecolorOptions {
    pub const fn new(dark_mode: bool, invert_images: bool) -> Self {
        Self {
            dark_mode,
            invert_images,
        }
    }
}

/// Applies Nord-palette dark mode recoloring to a tightly packed RGB24 buffer.
///
/// When `invert_images` is `false`, only neutral (low-saturation) pixels are
/// remapped so color illustrations and diagrams remain untouched. When
/// `invert_images` is `true`, all pixels are inverted into the Nord range so
/// scanned pages and light-background diagrams invert cleanly.
pub fn apply_recolor(rgb: &mut [u8], opts: RecolorOptions) {
    if !opts.dark_mode {
        return;
    }
    const DARK: [u16; 3] = [46, 52, 64];
    const LIGHT: [u16; 3] = [236, 239, 244];

    for pixel in rgb.chunks_exact_mut(3) {
        if !opts.invert_images {
            let min = pixel[0].min(pixel[1]).min(pixel[2]);
            let max = pixel[0].max(pixel[1]).max(pixel[2]);
            if max - min > 20 {
                continue;
            }
        }
        for (channel, (dark, light)) in pixel.iter_mut().zip(DARK.into_iter().zip(LIGHT)) {
            *channel = (dark + (255 - *channel as u16) * (light - dark) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_mode_leaves_pixels_unchanged() {
        let mut rgb = [255, 255, 255, 0, 0, 0, 20, 100, 200];
        let expected = rgb;
        apply_recolor(&mut rgb, RecolorOptions::new(false, false));
        assert_eq!(rgb, expected);
        apply_recolor(&mut rgb, RecolorOptions::new(false, true));
        assert_eq!(rgb, expected);
    }

    #[test]
    fn dark_theme_recolors_neutral_page_and_preserves_color() {
        let mut rgb = [255, 255, 255, 0, 0, 0, 20, 100, 200];
        apply_recolor(&mut rgb, RecolorOptions::new(true, false));
        assert_eq!(&rgb[..3], &[46, 52, 64]);
        assert_eq!(&rgb[3..6], &[236, 239, 244]);
        assert_eq!(&rgb[6..], &[20, 100, 200]);
    }

    #[test]
    fn invert_images_also_inverts_colored_pixels() {
        let mut rgb = [255, 255, 255, 0, 0, 0, 20, 100, 200];
        apply_recolor(&mut rgb, RecolorOptions::new(true, true));
        assert_eq!(&rgb[..3], &[46, 52, 64]);
        assert_eq!(&rgb[3..6], &[236, 239, 244]);
        assert_ne!(&rgb[6..], &[20, 100, 200]);
    }
}
