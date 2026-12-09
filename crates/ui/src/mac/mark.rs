//! The product's brand mark as a template image, for the menu bar. macOS tints a template
//! for light, dark and wallpaper-coloured menu bars, and when its item is highlighted, so
//! it stays visible on all of them. The shapes come from `blankr_core::mark` and are drawn
//! again at whatever scale the screen has, so they are always sharp.

use blankr_core::mark::{Mark, Shape};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_app_kit::{NSBezierPath, NSColor, NSImage, NSLineCapStyle};
use objc2_foundation::{NSPoint, NSRect, NSSize};

/// How much of the square the mark's longer side takes.
const FILL: f64 = 0.9;
/// A quarter circle's control point, as a share of the radius.
const ARC: f64 = 0.552_284_75;

/// A template image of `mark`, `side` points square.
pub fn mark_image(mark: &'static Mark, side: f64) -> Retained<NSImage> {
    let draw = RcBlock::new(move |area: NSRect| -> Bool {
        // The image is drawn flipped, so the shapes' own y-down numbers apply as they are.
        let size = area.size.width.min(area.size.height);
        let (scale, x0, y0) = mark.fit(size, FILL);
        let (left, top, ..) = mark.bounds;
        let at = |x: f64, y: f64| {
            NSPoint::new(area.origin.x + x0 + (x - left) * scale, area.origin.y + y0 + (y - top) * scale)
        };
        // Only the shape matters to a template: it is used as a mask.
        NSColor::blackColor().set();
        for shape in mark.shapes {
            match *shape {
                Shape::Line { from, to, width } => {
                    let path = NSBezierPath::bezierPath();
                    path.moveToPoint(at(from.0, from.1));
                    path.lineToPoint(at(to.0, to.1));
                    path.setLineWidth(width * scale);
                    path.setLineCapStyle(NSLineCapStyle::Round);
                    path.stroke();
                }
                Shape::Bowl { center: (cx, cy), radius: r, width } => {
                    let path = NSBezierPath::bezierPath();
                    path.moveToPoint(at(cx - r, cy));
                    path.curveToPoint_controlPoint1_controlPoint2(
                        at(cx, cy + r),
                        at(cx - r, cy + ARC * r),
                        at(cx - ARC * r, cy + r),
                    );
                    path.curveToPoint_controlPoint1_controlPoint2(
                        at(cx + r, cy),
                        at(cx + ARC * r, cy + r),
                        at(cx + r, cy + ARC * r),
                    );
                    path.setLineWidth(width * scale);
                    path.setLineCapStyle(NSLineCapStyle::Round);
                    path.stroke();
                }
                Shape::Dot { center: (cx, cy), radius } => {
                    let c = at(cx, cy);
                    let r = radius * scale;
                    let square = NSRect::new(NSPoint::new(c.x - r, c.y - r), NSSize::new(2.0 * r, 2.0 * r));
                    NSBezierPath::bezierPathWithOvalInRect(square).fill();
                }
            }
        }
        Bool::YES
    });
    let image = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), true, &draw);
    image.setTemplate(true);
    image
}
