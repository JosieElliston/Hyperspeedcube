//! Serializable description of how to draw a puzzle, independent of its state.
//!
//! A draw file captures the camera, colors, and piece styles of a
//! [`PuzzleView`] so that the same view can be rendered again later, such as
//! by the `render` CLI subcommand. Puzzle elements are referred to by name
//! (colors) or by filter expression (pieces), never by internal index.

use hsc_draw::{DrawParams, NdEuclidCamera, PieceStyleValues};
use hsc_prefs::{FilterPieceSet, ModifiedPreset, Preferences, ViewPreferences};
use hypermath::pga::Motor;
use hyperpuzzle::Rgb;
use hyperpuzzle::prelude::*;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::styles::PieceStyleState;
use crate::{PuzzleSimulation, PuzzleView};

/// Serializable description of how to draw a puzzle, independent of its state.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DrawFile {
    /// Puzzle ID, such as `ft_cube(3)`.
    pub puzzle: String,

    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,

    /// Camera settings.
    pub camera: DrawFileCamera,

    /// Color of internal faces.
    pub internals_color: Rgb,
    /// Color of each puzzle color, by name.
    pub colors: IndexMap<String, Rgb>,
    /// Piece styles, in order of increasing priority. Each piece takes the
    /// style of the last rule whose piece set contains it.
    pub styles: Vec<DrawFileStyleRule>,
}

/// Camera settings for a [`DrawFile`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DrawFileCamera {
    /// View settings, such as FOV and lighting.
    pub view: ViewPreferences,
    /// Rotation applied to the puzzle before drawing it.
    pub rot: Motor,
    /// Linear factor by which to scale the puzzle.
    pub zoom: f32,
}

/// Style for a set of pieces in a [`DrawFile`].
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DrawFileStyleRule {
    /// Filter expression for the set of pieces to apply the style to, such as
    /// `@everything`. Checkbox filters are converted to expressions so that
    /// pieces are referred to by name rather than by index.
    pub pieces: String,
    /// Style to apply.
    pub style: PieceStyleValues,
}

impl DrawFile {
    /// Captures the current camera, colors, and filters of a view.
    ///
    /// Transient state such as hover highlighting is not included. Returns
    /// `None` if the puzzle backend does not support drawing.
    pub fn from_view(
        view: &PuzzleView,
        prefs: &Preferences,
        width: u32,
        height: u32,
    ) -> Option<Self> {
        let puzzle = view.puzzle();
        let nd_euclid = view.nd_euclid()?;
        let camera = &nd_euclid.camera;
        let outline_scale = camera.prefs().outline_scale;

        let style_values = |base| {
            PieceStyleState {
                base,
                ..Default::default()
            }
            .values(prefs, outline_scale)
        };

        let fallback = DrawFileStyleRule {
            pieces: FilterPieceSet::default().to_string(&*puzzle), // everything
            style: style_values(view.filters.fallback_style().clone()),
        };
        let rules = view
            .filters
            .rules_by_increasing_priority()
            .map(|rule| DrawFileStyleRule {
                pieces: rule.set.to_string(&*puzzle),
                style: style_values(rule.style.clone()),
            });

        let colors = view
            .colors
            .value
            .iter()
            .filter_map(|(name, palette_color)| {
                Some((name.to_string(), prefs.color_palette.get(palette_color)?))
            })
            .collect();

        Some(Self {
            puzzle: puzzle.meta.id.to_string(),
            width,
            height,
            camera: DrawFileCamera {
                view: camera.prefs().clone(),
                rot: camera.rot().clone(),
                zoom: camera.zoom,
            },
            internals_color: prefs.styles.internals_color,
            colors,
            styles: std::iter::once(fallback).chain(rules).collect(),
        })
    }

    /// Constructs draw parameters for the current state of a simulation,
    /// which must be of the puzzle named by [`Self::puzzle`].
    pub fn draw_params(&self, sim: &PuzzleSimulation) -> eyre::Result<DrawParams> {
        let puzzle = sim.puzzle_type();
        let puzzle_id = puzzle.meta.id.to_string();
        eyre::ensure!(
            self.puzzle == puzzle_id,
            "draw file is for puzzle {:?} but the puzzle is {puzzle_id:?}",
            self.puzzle,
        );
        let ndim = puzzle
            .components
            .get::<NdEuclidPuzzleGeometry>()
            .map_err(|_| eyre::eyre!("puzzle backend does not support drawing"))?
            .ndim();

        let mut cam = NdEuclidCamera::new(
            ndim,
            ModifiedPreset {
                value: self.camera.view.clone(),
                ..Default::default()
            },
        );
        cam.set_rot(self.camera.rot.clone());
        cam.zoom = self.camera.zoom;
        cam.target_size = [self.width, self.height];

        let mut sticker_colors = vec![[0; 3]; puzzle.colors.len()];
        for (name, rgb) in &self.colors {
            match puzzle.colors.names.lookup(name) {
                Some(color) => sticker_colors[color.to_index()] = rgb.rgb,
                None => log::warn!("draw file has unknown color {name:?}"),
            }
        }
        for name in puzzle.colors.names.list().iter_values() {
            if !self.colors.contains_key(&**name) {
                log::warn!("draw file is missing color {name:?}");
            }
        }

        // Each piece takes the style of the last rule that contains it.
        let piece_count = puzzle.pieces.len();
        let mut style_of_piece: PerPiece<Option<usize>> = puzzle.pieces.map_ref(|_, _| None);
        for (i, rule) in self.styles.iter().enumerate() {
            let set = FilterPieceSet::Expr(rule.pieces.clone());
            for piece in set.eval(puzzle).iter() {
                style_of_piece[piece] = Some(i);
            }
        }
        let mut piece_styles: Vec<(PieceStyleValues, PieceMask)> = self
            .styles
            .iter()
            .map(|rule| (rule.style, PieceMask::new_empty(piece_count)))
            .collect();
        let mut unstyled = PieceMask::new_empty(piece_count);
        for (piece, &style) in &style_of_piece {
            match style {
                Some(i) => piece_styles[i].1.insert(piece),
                None => unstyled.insert(piece),
            }
        }
        if !unstyled.is_empty() {
            log::warn!(
                "{} pieces are not matched by any style rule",
                unstyled.len()
            );
            piece_styles.push((PieceStyleValues::default(), unstyled));
        }
        piece_styles.retain(|(_, pieces)| !pieces.is_empty());

        let render_data = sim.unwrap_render_data::<NdEuclidPuzzleStateRenderData>();
        let piece_transforms = render_data
            .piece_transforms
            .map_ref(|_, transform| transform.euclidean_rotation_matrix().at_ndim(ndim));

        Ok(DrawParams {
            ndim,
            cam,
            cursor_pos: None,
            is_dragging_view: false,
            internals_color: self.internals_color.rgb,
            sticker_colors,
            piece_styles,
            piece_transforms,
        })
    }
}

#[cfg(test)]
mod tests {
    use hsc_prefs::StyleColorMode;
    use hypermath::assert_approx_eq;

    use super::*;

    #[test]
    fn test_draw_file_yaml_roundtrip() {
        let rots = [
            Motor::ident(4),
            Motor::from_angle_in_axis_plane(0, 1, 0.7),
            Motor::from_angle_in_axis_plane(1, 3, 0.3) * Motor::from_angle_in_axis_plane(0, 2, 1.1),
            Motor::vector_reflection(hypermath::vector![1.0, 2.0, 3.0]).unwrap(),
        ];
        for rot in rots {
            let draw_file = DrawFile {
                puzzle: "ft_cube(3)".to_owned(),
                width: 640,
                height: 480,
                camera: DrawFileCamera {
                    view: ViewPreferences::default(),
                    rot: rot.clone(),
                    zoom: 0.75,
                },
                internals_color: Rgb { rgb: [1, 2, 3] },
                colors: [("R".to_owned(), Rgb { rgb: [255, 0, 0] })]
                    .into_iter()
                    .collect(),
                styles: vec![DrawFileStyleRule {
                    pieces: "@everything".to_owned(),
                    style: PieceStyleValues {
                        face_opacity: 255,
                        face_color: StyleColorMode::FromSticker,
                        outline_opacity: 128,
                        outline_color: StyleColorMode::FixedColor {
                            color: Rgb { rgb: [0, 0, 0] },
                        },
                        outline_lighting: true,
                        outline_size: 1.5,
                    },
                }],
            };
            let yaml = serde_norway::to_string(&draw_file).unwrap();
            let roundtripped: DrawFile = serde_norway::from_str(&yaml).unwrap();

            // Motors only round-trip approximately, and may change `ndim`.
            assert_approx_eq!(rot, roundtripped.camera.rot.to_ndim_at_least(rot.ndim()));
            let roundtripped_without_rot = DrawFile {
                camera: DrawFileCamera {
                    rot: rot.clone(),
                    ..roundtripped.camera
                },
                ..roundtripped
            };
            assert_eq!(roundtripped_without_rot, draw_file);
        }
    }
}
