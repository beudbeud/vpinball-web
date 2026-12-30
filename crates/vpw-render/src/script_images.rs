//! Textures referenced by VPX scripts, including names assembled at runtime.
use crate::prepared::{PreparedPicture, PreparedPictures};
use crate::scene::{SceneImages, create_image_texture, has_alpha_cached};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
// WebGPU handles stay on their owning worker. Native offscreen renderers
// can be shared across threads by the test harness.
#[cfg(target_arch = "wasm32")]
use std::rc::Rc as Shared;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc as Shared;
use vpw_table::geometry::Image;

#[derive(Clone)]
pub(crate) struct Picture {
    pub view: wgpu::TextureView,
    pub alpha_test: f32,
    pub translucent: bool,
}

enum Source {
    Pending(Image),
    Prepared {
        picture: PreparedPicture,
        name: String,
        alpha_test: f32,
    },
    Ready(Picture),
    Failed,
}

/// Flashers and moving parts share one catalog for the life of a table.
/// Lookups only happen on a binding change, never on an intensity change.
#[derive(Clone, Default)]
pub(crate) struct ScriptImages(Shared<Mutex<HashMap<String, Source>>>);

impl ScriptImages {
    pub fn new<'a>(
        images: impl Iterator<Item = Cow<'a, Image>>,
        mut cache: SceneImages,
        prepared: &PreparedPictures,
    ) -> Self {
        let mut sources = HashMap::new();
        for image in images {
            if image.redrawn || image.name.is_empty() {
                continue;
            }
            let key = image.name.to_ascii_lowercase();
            sources.entry(key).or_insert_with(|| {
                if let Some((_, view)) = cache.textures.remove(&image.name) {
                    Source::Ready(Picture {
                        view,
                        alpha_test: if image.has_alpha {
                            image.alpha_test
                        } else {
                            -1.0
                        },
                        translucent: has_alpha_cached(&mut cache.alpha, Some(&image)),
                    })
                } else if let Some(picture) = prepared.get(&image.name) {
                    Source::Prepared {
                        picture: picture.clone(),
                        name: image.name.clone(),
                        alpha_test: if image.has_alpha {
                            image.alpha_test
                        } else {
                            -1.0
                        },
                    }
                } else {
                    // Keep only assets without a GPU copy. On the player path
                    // these move out of the scene without copying encoded bytes.
                    Source::Pending(image.into_owned())
                }
            });
        }
        Self(Shared::new(Mutex::new(sources)))
    }

    pub fn resolve(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &str,
    ) -> Option<Picture> {
        let mut sources = self.0.lock().expect("script texture catalog");
        let source = sources.get_mut(key)?;
        if let Source::Pending(image) = source {
            *source = match create_image_texture(device, queue, image, true) {
                Some((texture, translucent)) => Source::Ready(Picture {
                    view: texture.create_view(&Default::default()),
                    alpha_test: if image.has_alpha {
                        image.alpha_test
                    } else {
                        -1.0
                    },
                    translucent,
                }),
                None => Source::Failed,
            };
        }
        if let Source::Prepared {
            picture,
            name,
            alpha_test,
        } = source
        {
            *source = match picture.upload(device, queue, name) {
                Some(texture) => Source::Ready(Picture {
                    view: texture.create_view(&Default::default()),
                    alpha_test: *alpha_test,
                    translucent: picture.translucent,
                }),
                None => Source::Failed,
            };
        }
        match source {
            Source::Ready(picture) => Some(picture.clone()),
            _ => None,
        }
    }
}
