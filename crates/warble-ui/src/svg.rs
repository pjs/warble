// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Draws small vector pictures: icons in one colour, and pictures with colours of their own.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use resvg::{tiny_skia, usvg};

/// A drawn picture, its colours multiplied by their alpha.
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Pictures that have been read before.
#[derive(Default)]
pub struct Svgs {
    trees: HashMap<Arc<str>, Option<Rc<usvg::Tree>>>,
}

impl Svgs {
    /// The width and height a picture asks for.
    pub fn size(&mut self, src: &Arc<str>) -> Option<(f32, f32)> {
        self.tree(src).map(|t| (t.size().width(), t.size().height()))
    }

    fn tree(&mut self, src: &Arc<str>) -> Option<Rc<usvg::Tree>> {
        self.trees
            .entry(src.clone())
            .or_insert_with(|| {
                match usvg::Tree::from_str(src, &usvg::Options::default(), &usvg::Resolvers::default()) {
                    Ok(t) => Some(Rc::new(t)),
                    Err(e) => {
                        log::warn!("a picture could not be read: {e}");
                        None
                    }
                }
            })
            .clone()
    }

    /// Draws a picture to cover the given number of pixels, keeping its shape.
    pub fn draw(&mut self, src: &Arc<str>, width: u32, height: u32) -> Option<Raster> {
        let tree = self.tree(src)?;
        let mut map = tiny_skia::Pixmap::new(width, height)?;
        let (w, h) = (tree.size().width(), tree.size().height());
        let k = (width as f32 / w).max(height as f32 / h);
        let at = tiny_skia::Transform::from_scale(k, k)
            .post_translate((width as f32 - w * k) / 2.0, (height as f32 - h * k) / 2.0);
        resvg::render(&tree, at, &mut map.as_mut());
        Some(Raster { width, height, data: map.take() })
    }
}
