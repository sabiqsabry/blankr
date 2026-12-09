//! Each product's brand mark as a few shapes, so the menu bar and the tray can draw it in
//! one colour at any size. The shapes come from the same numbers as the product's icon
//! artwork, on its 1024 point canvas, so nothing here has to be exported again when the
//! artwork is.
//!
//! macOS draws the shapes into a template image, which the system tints for light, dark
//! and coloured menu bars. Windows rasterises them with [`Mark::coverage`] in the colour
//! [`tray_ink`] picks for the taskbar.

/// One piece of a mark. All sizes are in the mark's own units; y grows downwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    /// A straight stroke with round ends.
    Line { from: (f64, f64), to: (f64, f64), width: f64 },
    /// The lower half of a circle drawn as a stroke with round ends (a bowl).
    Bowl { center: (f64, f64), radius: f64, width: f64 },
    /// A filled circle.
    Dot { center: (f64, f64), radius: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    /// The area the finished mark covers: left, top, right, bottom.
    pub bounds: (f64, f64, f64, f64),
    pub shapes: &'static [Shape],
}

fn to_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0) };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

impl Shape {
    /// How far a point is from the shape's edge: negative inside.
    fn distance(&self, p: (f64, f64)) -> f64 {
        match *self {
            Shape::Line { from, to, width } => to_segment(p, from, to) - width / 2.0,
            Shape::Dot { center, radius } => (p.0 - center.0).hypot(p.1 - center.1) - radius,
            Shape::Bowl { center, radius, width } => {
                let around = if p.1 >= center.1 {
                    ((p.0 - center.0).hypot(p.1 - center.1) - radius).abs()
                } else {
                    let ends = [(center.0 - radius, center.1), (center.0 + radius, center.1)];
                    ends.iter().map(|e| (p.0 - e.0).hypot(p.1 - e.1)).fold(f64::MAX, f64::min)
                };
                around - width / 2.0
            }
        }
    }
}

impl Mark {
    /// Where the mark sits in a square of `side` units, with its longer side taking
    /// `fill` of it: the scale and the offset of its top-left corner.
    pub fn fit(&self, side: f64, fill: f64) -> (f64, f64, f64) {
        let (left, top, right, bottom) = self.bounds;
        let (width, height) = (right - left, bottom - top);
        let scale = side * fill / width.max(height);
        (scale, (side - width * scale) / 2.0, (side - height * scale) / 2.0)
    }

    /// How much of a pixel is covered, from 0 to 255, for a square picture of `side`
    /// pixels, row by row from the top. Edges are anti-aliased.
    pub fn coverage(&self, side: usize, fill: f64) -> Vec<u8> {
        let (scale, x0, y0) = self.fit(side as f64, fill);
        let (left, top, ..) = self.bounds;
        let mut pixels = Vec::with_capacity(side * side);
        for row in 0..side {
            for column in 0..side {
                let point = (left + (column as f64 + 0.5 - x0) / scale, top + (row as f64 + 0.5 - y0) / scale);
                let distance = self.shapes.iter().map(|s| s.distance(point)).fold(f64::MAX, f64::min);
                pixels.push(((0.5 - distance * scale).clamp(0.0, 1.0) * 255.0).round() as u8);
            }
        }
        pixels
    }
}

/// blankr.'s mark: a round-ended line and a full stop.
pub const BLANKR_MARK: Mark = Mark {
    bounds: (409.0, 342.0, 614.0, 681.0),
    shapes: &[
        Shape::Line { from: (430.5, 364.0), to: (430.5, 659.0), width: 44.0 },
        Shape::Dot { center: (555.5, 580.5), radius: 59.0 },
    ],
};

/// buddi's mark: one stroke, tall on the left, that curves round to hold a dot.
pub const BUDDI_MARK: Mark = Mark {
    bounds: (329.0, 299.0, 703.0, 719.0),
    shapes: &[
        Shape::Line { from: (360.0, 330.0), to: (360.0, 532.0), width: 62.0 },
        Shape::Bowl { center: (516.0, 532.0), radius: 156.0, width: 62.0 },
        Shape::Line { from: (672.0, 532.0), to: (672.0, 496.0), width: 62.0 },
        Shape::Dot { center: (516.0, 496.0), radius: 68.0 },
    ],
};

/// The colour a tray icon is drawn in: dark on a light taskbar, white on a dark one.
/// The taskbar follows its own setting (`SystemUsesLightTheme`), not the panel's theme.
pub fn tray_ink(taskbar_is_light: bool) -> (u8, u8, u8) {
    if taskbar_is_light { (0x1D, 0x1D, 0x1F) } else { (0xFF, 0xFF, 0xFF) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(pixels: &[u8], side: usize, x: f64, y: f64, mark: &Mark, fill: f64) -> u8 {
        let (scale, x0, y0) = mark.fit(side as f64, fill);
        let (left, top, ..) = mark.bounds;
        let column = (x0 + (x - left) * scale) as usize;
        let row = (y0 + (y - top) * scale) as usize;
        pixels[row * side + column]
    }

    #[test]
    fn both_marks_are_drawn_where_they_should_be() {
        for (mark, inside, outside) in
            [(&BLANKR_MARK, (555.5, 580.5), (600.0, 400.0)), (&BUDDI_MARK, (516.0, 496.0), (516.0, 400.0))]
        {
            let pixels = mark.coverage(64, 0.9);
            assert_eq!(at(&pixels, 64, inside.0, inside.1, mark, 0.9), 255);
            assert_eq!(at(&pixels, 64, outside.0, outside.1, mark, 0.9), 0);
        }
        // The bowl of buddi's mark joins its two sides.
        let pixels = BUDDI_MARK.coverage(64, 0.9);
        assert_eq!(at(&pixels, 64, 516.0, 688.0, &BUDDI_MARK, 0.9), 255);
        assert_eq!(at(&pixels, 64, 360.0, 400.0, &BUDDI_MARK, 0.9), 255);
    }

    #[test]
    fn the_mark_fits_inside_its_square_and_stays_centred() {
        let side = 32;
        for mark in [BLANKR_MARK, BUDDI_MARK] {
            let pixels = mark.coverage(side, 0.9);
            let rows: Vec<usize> =
                (0..side).filter(|&r| pixels[r * side..(r + 1) * side].iter().any(|&a| a > 0)).collect();
            let columns: Vec<usize> = (0..side).filter(|&c| (0..side).any(|r| pixels[r * side + c] > 0)).collect();
            assert!(rows[0] >= 1 && *rows.last().unwrap() <= side - 2);
            assert!(columns[0] >= 1 && *columns.last().unwrap() <= side - 2);
            // Equal margins on both sides, give or take a pixel.
            assert!((rows[0] as i64 - (side - 1 - rows.last().unwrap()) as i64).abs() <= 1);
            assert!((columns[0] as i64 - (side - 1 - columns.last().unwrap()) as i64).abs() <= 1);
        }
    }

    #[test]
    fn the_tray_icon_contrasts_with_the_taskbar() {
        assert_eq!(tray_ink(false), (255, 255, 255));
        let (r, g, b) = tray_ink(true);
        assert!(u32::from(r) + u32::from(g) + u32::from(b) < 150);
    }
}
