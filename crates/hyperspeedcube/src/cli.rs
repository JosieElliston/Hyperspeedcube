use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use eyre::{Context, OptionExt, Result, bail, eyre};
use hsc_draw::{GraphicsState, NdEuclidPuzzleRenderer};
use hsc_view::{DrawFile, PuzzleSimulation};
use hyperpuzzle::prelude::NdEuclidPuzzleStateRenderData;
use hyperpuzzle::{CatalogId, Puzzle, PuzzleListEntry};
use itertools::Itertools;
use serde::Serialize;

// TODO: specify log file via CLI

/// Hyperspeedcube command-line interface
///
/// If no subcommand is specified, then the GUI is opened.
#[derive(Debug, clap::Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
pub(crate) struct Args {
    #[command(subcommand)]
    pub subcommand: Option<Subcommand>,
    // /// Log file to open in the GUI.
    // #[arg(value_parser)]
    // pub input_file: Option<clio::Input>,
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum Subcommand {
    /// Print program info and credits in Markdown.
    About,
    /// Print information about a puzzle or generator as JSON.
    Puzzle {
        /// Puzzle or generator ID(s) (such as `ft_cube` or `ft_cube(3)`)
        ids: Vec<String>,
    },
    /// Print all non-experimental puzzle and puzzle generator IDs.
    Puzzles {
        /// List only non-generated puzzles.
        #[arg(short, long)]
        puzzles: bool,
        /// List only generators.
        #[arg(short, long)]
        generators: bool,
        /// List only generator examples.
        #[arg(short, long)]
        examples: bool,

        /// Include experimental puzzles.
        #[arg(short = 'x', long)]
        experimental: bool,

        /// Query expression(s) to search for.
        query: Vec<String>,
    },
    /// Print all tags.
    Tags,
    /// Verify a log file and print info about it as JSON.
    Verify {
        /// Log file to verify, use '-' for stdin.
        #[arg(value_parser)]
        log_file: clio::Input,

        /// Don't verify that the puzzle was actually solved.
        #[arg(long)]
        fast: bool,
    },
    /// Render a puzzle to a PNG image.
    Render {
        /// Draw file specifying the camera, colors, and piece styles, exported
        /// from the image generator.
        draw_file: PathBuf,
        /// Log file to take the puzzle state from. If omitted, the puzzle is
        /// drawn solved.
        log_file: Option<PathBuf>,
        /// Number of undoable actions (twists or twist groups) to apply after
        /// the scramble, as if by undoing or redoing in the GUI. Defaults to
        /// all of them.
        #[arg(short, long)]
        action: Option<usize>,
        /// Rotate the camera so that the end of the log is drawn in the solved
        /// orientation, undoing any whole-puzzle rotation that the log ends
        /// with. Requires every piece to end in the same orientation.
        #[arg(long, requires = "log_file")]
        align_to_end: bool,
        /// Output PNG file. Overwritten if it exists.
        #[arg(short, long)]
        output: PathBuf,
    },
}

pub(crate) fn exec(subcommand: Subcommand) -> Result<()> {
    match subcommand {
        Subcommand::About => {
            hyperpuzzle::load_global_catalog();
            println!("{}", crate::about_text());
            Ok(())
        }

        Subcommand::Puzzle { ids } => {
            hyperpuzzle::load_global_catalog();
            let catalog = hyperpuzzle::catalog();
            let mut requested_puzzles = vec![];
            for puzzle_id in ids {
                let catalog_id = CatalogId::from_str(&puzzle_id)
                    .map_err(|e| eyre!("error parsing ID string: {e}"))?;
                let puzzle_list_entry = catalog.build_blocking::<PuzzleListEntry>(&catalog_id)?;
                requested_puzzles.push(puzzle_list_entry.to_cli());
            }
            write_json_output(&requested_puzzles)?;
            Ok(())
        }

        Subcommand::Puzzles {
            puzzles,
            generators,
            examples,

            experimental,

            query,
        } => {
            let all = (!puzzles && !generators && !examples) || (puzzles && generators && examples);
            hyperpuzzle::load_global_catalog();
            let catalog = hyperpuzzle::catalog();

            let mut entries = catalog.puzzle_list.clone();

            // Filter by type
            if !all {
                entries.retain(|meta| {
                    let Some(generator) =
                        catalog.get_versioned_generator::<PuzzleListEntry>(&meta.id.base)
                    else {
                        log::warn!(
                            "puzzle list entry {} has no corresponding generator",
                            meta.id
                        );
                        return false;
                    };
                    let is_generator = !generator.params.is_empty();
                    let is_example = meta.tags.has_present("generated");

                    generators && is_generator
                        || examples && is_example
                        || puzzles && !is_generator && !is_example
                });
            }

            // Filter by experimental
            if !experimental {
                entries.retain(|meta| !meta.tags.is_experimental());
            }

            // Filter by query
            let query_str = query.join(" ");
            let ids = if !query_str.is_empty() {
                let query = crate::gui::Query::from_str(&query_str);
                entries
                    .iter()
                    .filter_map(|entry| query.try_match(entry))
                    .sorted_unstable()
                    .map(|query_match| &query_match.object.id)
                    .collect_vec()
            } else {
                entries
                    .iter()
                    .sorted_unstable()
                    .map(|meta| &meta.id)
                    .collect_vec()
            };

            for id in ids {
                println!("{id}");
            }

            Ok(())
        }

        Subcommand::Tags => {
            for tag in hyperpuzzle::TAGS.all_tags() {
                println!("{tag}");
            }
            Ok(())
        }

        Subcommand::Verify { mut log_file, fast } => {
            log::trace!("Loading global catalog ...");
            hyperpuzzle::load_global_catalog();

            let mut buffer = String::new();
            log_file
                .read_to_string(&mut buffer)
                .context("error reading log file")?;
            log::trace!("Deserializing log file ...");
            let (log_file, _warnings) =
                hsc_log::deserialize(&buffer).context("error deserializing log file")?;

            let catalog = hyperpuzzle::catalog();

            let facts = log_file
                .solves
                .iter()
                .filter_map(|solve| {
                    hsc_log::verify::verify(
                        &catalog,
                        solve,
                        if fast {
                            hsc_log::verify::VerificationOptions::QUICK
                        } else {
                            hsc_log::verify::VerificationOptions::FULL
                        },
                    )
                    .map_err(|e| eprintln!("{e}"))
                    .ok()
                })
                .collect_vec();

            write_json_output(&facts)
        }

        Subcommand::Render {
            draw_file,
            log_file,
            action,
            align_to_end,
            output,
        } => render(
            &draw_file,
            log_file.as_deref(),
            action,
            align_to_end,
            &output,
        ),
    }
}

fn render(
    draw_file_path: &Path,
    log_file_path: Option<&Path>,
    action: Option<usize>,
    align_to_end: bool,
    output_path: &Path,
) -> Result<()> {
    let draw_file: DrawFile = serde_norway::from_str(
        &std::fs::read_to_string(draw_file_path).context("error reading draw file")?,
    )
    .context("error parsing draw file")?;

    let solve = log_file_path
        .map(|path| -> Result<hsc_log::Solve> {
            let contents = std::fs::read_to_string(path).context("error reading log file")?;
            let (log_file, _warnings) =
                hsc_log::deserialize(&contents).context("error deserializing log file")?;
            let mut solves = log_file.solves.into_iter();
            let solve = solves.next().ok_or_eyre("log file contains no solves")?;
            if solves.next().is_some() {
                log::warn!("log file contains multiple solves; using the first one");
            }
            Ok(solve)
        })
        .transpose()?;

    let puzzle_id = match &solve {
        Some(solve) => &solve.puzzle.id,
        None => &draw_file.puzzle,
    };
    hyperpuzzle::load_global_catalog();
    let catalog_id = CatalogId::from_str(puzzle_id)
        .map_err(|e| eyre!("error parsing puzzle ID {puzzle_id:?}: {e}"))?;
    let puzzle = hyperpuzzle::catalog()
        .build_blocking::<Puzzle>(&catalog_id)
        .map_err(|e| eyre!("error building puzzle {puzzle_id:?}: {e}"))?;

    let mut sim = match &solve {
        Some(solve) => PuzzleSimulation::deserialize(&puzzle, solve),
        None => PuzzleSimulation::new(&puzzle),
    };
    let end_rot = if align_to_end {
        sim.seek_to_action(None)?;
        let render_data = sim.unwrap_render_data::<NdEuclidPuzzleStateRenderData>();
        let mut transforms = render_data.piece_transforms.iter_values();
        let first = transforms
            .next()
            .ok_or_eyre("puzzle has no pieces")?
            .clone();
        eyre::ensure!(
            transforms.all(|t| t.is_equivalent_to(&first)),
            "--align-to-end requires every piece to end in the same orientation",
        );
        Some(first)
    } else {
        None
    };

    let total = sim.seek_to_action(action)?;
    log::info!(
        "rendering after action {} of {total} (STM {})",
        action.unwrap_or(total),
        sim.stm_count(),
    );

    let mut draw_params = draw_file.draw_params(&sim)?;
    if let Some(end_rot) = end_rot {
        // The camera transform is applied after the piece transforms.
        let rot = draw_params.cam.rot() * &end_rot.reverse();
        draw_params.cam.set_rot(rot);
    }

    let gfx = headless_graphics_state()?;
    let mut renderer = NdEuclidPuzzleRenderer::new(&gfx, &puzzle)
        .ok_or_eyre("puzzle backend does not support drawing")?;
    renderer.draw_puzzle(&draw_params)?;
    let image = renderer.screenshot(draw_file.width, draw_file.height)?;
    image.save(output_path).context("error saving image")?;
    Ok(())
}

/// Creates a graphics state without a window.
fn headless_graphics_state() -> Result<Arc<GraphicsState>> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .context("error requesting graphics adapter")?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("hyperspeedcube_headless_device"),
        required_features: crate::WGPU_REQUIRED_FEATURES,
        required_limits: crate::wgpu_required_limits(adapter.limits().max_texture_dimension_2d),
        ..Default::default()
    }))
    .context("error requesting graphics device")?;
    Ok(Arc::new(GraphicsState::new(&device, &queue)))
}

fn write_json_output<T: Serialize>(value: &T) -> Result<()> {
    serde_json::to_writer_pretty(std::io::stdout(), value)
        .context("error serializing data and writing to stdout")?;
    println!();
    Ok(())
}
