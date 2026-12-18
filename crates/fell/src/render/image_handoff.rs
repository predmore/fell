//! Keep shared opaque image pixels under the renderer fade.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, ContentMask, IntoElement, Pixels, RenderImage, Styled, Window, canvas,
    point, px, size,
};

use super::webview::{Snapshot, WebRaster};

#[derive(Clone)]
pub(crate) struct ImageHandoff {
    web_images: Arc<[WebRaster]>,
    web_width: f32,
    web: Rc<Cell<Option<Bounds<Pixels>>>>,
    native: Rc<RefCell<Vec<NativeRaster>>>,
}

struct NativeRaster {
    source: Arc<str>,
    image: Arc<RenderImage>,
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
}

impl ImageHandoff {
    pub(crate) fn new(picture: &Snapshot) -> Option<Self> {
        (!picture.wide
            && !picture.clipped
            && picture.last_row_color.is_none()
            && !picture.remote_rasters.is_empty())
        .then(|| Self {
            web_images: picture.remote_rasters.clone(),
            web_width: picture.width,
            web: Rc::default(),
            native: Rc::default(),
        })
    }

    pub(crate) fn web_probe(&self) -> AnyElement {
        let web = self.web.clone();
        canvas(move |bounds, _, _| web.set(Some(bounds)), |_, _, _, _| {})
            .absolute()
            .inset_0()
            .into_any_element()
    }

    pub(crate) fn native_probe(
        &self,
        source: &Arc<str>,
        image: &Arc<RenderImage>,
    ) -> Option<gpui::Canvas<()>> {
        if !self
            .web_images
            .iter()
            .any(|web| web.source == source.as_ref())
        {
            return None;
        }
        let native = self.native.clone();
        let source = source.clone();
        let image = image.clone();
        Some(canvas(
            move |bounds, window, _| {
                if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                    native.borrow_mut().push(NativeRaster {
                        source,
                        bounds: gpui::ObjectFit::Contain.get_bounds(bounds, image.size(0)),
                        clip: window.content_mask().bounds,
                        image,
                    });
                }
            },
            |_, _, _, _| {},
        ))
    }

    pub(crate) fn paint(&self, window: &mut Window) {
        let Some(web) = self.web.get() else {
            return;
        };
        let scale = f32::from(web.size.width) / self.web_width;
        for raster in self.native.borrow().iter() {
            for slot in self.web_images.iter() {
                if slot.source != raster.source.as_ref() {
                    continue;
                }
                let [x, y, w, h] = slot.rect;
                let rect = Bounds::new(
                    web.origin + point(px(x * scale), px(y * scale)),
                    size(px(w * scale), px(h * scale)),
                );
                if let Some(bounds) = common_bounds(raster.bounds, rect, raster.clip) {
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        let _ = window.paint_image(
                            raster.bounds,
                            raster.bounds,
                            Default::default(),
                            raster.image.clone(),
                            0,
                            false,
                        );
                    });
                    break;
                }
            }
        }
    }
}

/// Allow raster rounding at the edges. A moved or resized image uses the
/// normal renderer transition, with no copy left behind at its old position.
fn common_bounds(
    native: Bounds<Pixels>,
    web: Bounds<Pixels>,
    clip: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let tolerance = px(2.);
    if (native.left() - web.left()).abs() > tolerance
        || (native.right() - web.right()).abs() > tolerance
        || (native.top() - web.top()).abs() > tolerance
        || (native.bottom() - web.bottom()).abs() > tolerance
    {
        return None;
    }
    let intersection = native.intersect(&web).intersect(&clip);
    (intersection.size.width > px(0.) && intersection.size.height > px(0.)).then_some(intersection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_covers_only_the_common_visible_pixels_of_aligned_images() {
        let native = Bounds::new(point(px(10.), px(20.)), size(px(60.), px(40.)));
        let web = Bounds::new(point(px(10.), px(21.)), native.size);
        let clip = Bounds::new(point(px(0.), px(25.)), size(px(100.), px(30.)));
        let common = Bounds::new(point(px(10.), px(25.)), size(px(60.), px(30.)));
        assert_eq!(common_bounds(native, web, clip), Some(common));
        let moved = Bounds::new(point(px(10.), px(24.)), native.size);
        assert_eq!(common_bounds(native, moved, clip), None);
    }
}
