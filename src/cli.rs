// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2022 Adrian <adrian.eddy at gmail>

use argh::FromArgs;
use cpp::*;
use gyroflow_core::*;
use std::sync::Arc;
use std::time::Instant;
use qmetaobject::QString;
use std::cell::RefCell;
use std::collections::HashMap;
use crate::rendering;
use crate::rendering::render_queue::*;
use indicatif::{ProgressBar, MultiProgress, ProgressState, ProgressStyle};
use gyroflow_core::filesystem::path_to_url;

cpp! {{
    struct TraitObject2 { void *data; void *vtable; };
    #include <QCoreApplication>
    #include <QFileSystemWatcher>
    #include <QTimer>
    #include <QDirIterator>
    #include <QFileInfo>
    #include <QDateTime>
    #include <QMap>

    QCoreApplication *globalApp = nullptr;
}}
macro_rules! connect {
    ($obj_ptr:ident, $obj_borrowed:ident, $signal:ident, $cb:expr) => {
        qmetaobject::connect($obj_ptr, $obj_borrowed.$signal.to_cpp_representation(&*$obj_borrowed), $cb);
    };
}

/** Gyroflow v1.7.1
Video stabilization using gyroscope data
Exit codes: 0 - success, 1 - render failure, 2 - invalid arguments
With input files only and no options, it does what "Default CLI behavior" in the app's Advanced settings says: renders them (the default), opens them in the app or adds them to its render queue
*/
#[derive(FromArgs)]
struct Opts {
    /// input files: videos, image sequences (PNG, JPEG, EXR, DNG: their first frame, or all of them as eg. "A001_%06d.dng"), project files, lens profiles, presets
    #[argh(positional)]
    input: Vec<String>,

    /// overwrite if output file exists, default: false
    #[argh(switch, short = 'f')]
    overwrite: bool,

    /// number of parallel renders, default: 1
    #[argh(option, short = 'j', default = "1")]
    parallel_renders: i32,

    /// when done: 1 - shut down; 2 - reboot; 3 - sleep; 4 - hibernate; 5 - logout
    #[argh(option, short = 'd', default = "0")]
    when_done: i32,

    /// output parameters. Keys: codec ("H.264/AVC", "H.265/HEVC", "ProRes", "DNxHD", "CineForm", "EXR Sequence", "PNG Sequence", "AV1"), codec_options (ProRes: "Proxy", "LT", "Standard", "HQ", "4444", "4444XQ"; DNxHD: "DNxHR LB", "DNxHR SQ", "DNxHR HQ", "DNxHR HQX", "DNxHR 444"; PNG Sequence: "8-bit", "16-bit"), output_path (or output_folder + output_filename, both absolute), output_width, output_height, bitrate (Mbps), use_gpu, audio, pixel_format (eg. "P210LE"), audio_codec ("AAC", "PCM (s16le)", "PCM (s16be)", "PCM (s24le)", "PCM (s24be)", "Copy" - keeps the original audio, encodes AAC if the output format can't store it),interpolation ("Bilinear", "Bicubic", "Lanczos4", "EWA: RobidouxSharp", "EWA: Robidoux", "EWA: Mitchell", "EWA: Catmull-Rom"), encoder_options, keyframe_distance, preserve_other_tracks, pad_with_black, export_trims_separately, metadata ({{ 'comment': "..." }}). Eg. "{{ 'codec': 'ProRes', 'codec_options': 'HQ', 'pixel_format': 'P210LE', 'output_path': '/path/out.mov' }}"
    #[argh(option, short = 'p')]
    out_params: Option<String>,

    /// default output suffix, eg. "_stabilized"
    #[argh(option, short = 't')]
    suffix: Option<String>,

    /// synchronization parameters, eg. "{{ 'search_size': 3, 'processing_resolution': 720 }}"
    #[argh(option, short = 's')]
    sync_params: Option<String>,

    /// print progress to stdout in addition to progress bars
    #[argh(switch)]
    stdout_progress: bool,

    /// analyze the video optically before rendering and correct the motion data with it (Motion data -> Optical correction), with this strength in %, eg. 50. Files without motion data get all of their motion measured from the video
    #[argh(option)]
    optical_correction: Option<f64>,

    /// ignore the motion data in the files and measure all of the motion from the video (implies --optical-correction)
    #[argh(switch)]
    ignore_file_motion: bool,

    /// correct the motion data once per frame instead of per band of rows, eg. for a global shutter or a rolling shutter time that's unknown (implies --optical-correction)
    #[argh(switch)]
    optical_per_frame: bool,

    /// how the optical analysis follows the points: "klt" (default, corners), "dis" (dense optical flow, for low texture like sky or water; slower) or "gmflow" (AI dense optical flow; much slower) (implies --optical-correction)
    #[argh(option)]
    optical_tracking: Option<String>,

    /// export project file instead of rendering: 1 - default project, 2 - with gyro data, 3 - with processed gyro data, 4 - video + project file
    #[argh(option, default = "0")]
    export_project: u32,

    /// export metadata instead of rendering. <type>:<path>, where type is 1 - full metadata, 2 - parsed metadata, 3 - camera data. Eg. "3:camera.json"
    #[argh(option)]
    export_metadata: Option<String>,

    /// fields to include in the exported camera metadata file. Defaults to all: "{{ 'original': {{ 'gyroscope': true, 'accelerometer': true, 'quaternion': true, 'euler_angles': true }}, 'stabilized': {{ 'quaternion': true, 'euler_angles': true }}, 'zooming': {{ 'minimal_fovs': true, 'fovs': true, 'focal_length': true }} }}"
    #[argh(option)]
    export_metadata_fields: Option<String>,

    /// export STmap instead of rendering. <type>:<folder_path>, where type is 1 - single frame, 2 - all frames. Eg. "1:C:/stmaps/"
    #[argh(option)]
    export_stmap: Option<String>,

    /// preset (file or content directly), eg. "{{ 'version': 2, 'stabilization': {{ 'fov': 1.5 }} }}"
    #[argh(option)]
    preset: Option<String>,

    /// open file in the GUI (video or project)
    #[argh(option)]
    open: Option<String>,

    /// watch folder for automated processing
    #[argh(option)]
    watch: Option<String>,

    /// gyro file path
    #[argh(option, short = 'g')]
    gyro_file: Option<String>,

    /// frame rate of the image sequences. Default: the one their frames record (CinemaDNG), otherwise the last one entered in the GUI (30)
    #[argh(option)]
    image_sequence_fps: Option<f64>,

    /// processing device index. By default it uses the one set in the GUI
    #[argh(option, short = 'b')]
    processing_device: Option<i32>,

    /// rendering device, specify the GPU type. Eg. "nvidia", "intel", "amd", "apple m"
    #[argh(option, short = 'r')]
    rendering_device: Option<String>,

    /// don't use gpu video decoding, default: false
    #[argh(switch)]
    no_gpu_decoding: bool,

    /// print app version
    #[argh(switch)]
    version: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum FilesAction { Render, Open, AddToQueue }

/// What a command line with only files in it does: "Default CLI behavior" in the Advanced settings. "Open with" and files dropped
/// on the app's icon start it so. Any option asks for the command line itself, which renders
fn files_action() -> FilesAction {
    if std::env::args().skip(1).any(|x| x.starts_with('-')) { return FilesAction::Render; }
    match settings::get_u64("cliBehavior", 0) {
        1 => FilesAction::Open,
        2 => FilesAction::AddToQueue,
        _ => FilesAction::Render
    }
}

pub fn will_run_in_console() -> bool {
    if std::env::args().len() > 1 {
        if files_action() != FilesAction::Render { return false; }
        let opts: Opts = argh::from_env();
        if let Some(open) = opts.open {
            if !open.is_empty() {
                return false;
            }
        }
        return true;
    }
    false
}

/// Returns false when the app is to start instead: with `open_file` (`--open`) and `open_preset` (`--preset`), or with `open_files`,
/// the files of a command line that has nothing else, which go to the render queue if `add_to_queue` (see `files_action`)
pub fn run(open_file: &mut String, open_preset: &mut String, open_files: &mut Vec<String>, add_to_queue: &mut bool) -> bool {
    if std::env::args().len() > 1 {
        let opts: Opts = argh::from_env();

        if opts.version {
            println!("Gyroflow v{}", crate::util::get_version());
            return true;
        }

        let absolute_paths: Vec<String> = opts.input.iter().map(|file| {
            let path = std::path::PathBuf::from(file);
            if path.is_relative() {
                // The frames of an image sequence (`A001_%06d.dng`) aren't a file that can be resolved
                std::fs::canonicalize(&path).or_else(|_| std::path::absolute(&path)).unwrap_or(path).to_string_lossy().to_string()
            } else {
                file.clone()
            }
        }).collect();

        let (videos, mut lens_profiles, mut presets) = detect_types(&absolute_paths);
        // An image sequence is loaded as FFmpeg reads it, from its frames' pattern
        let videos: Vec<(String, Option<ImageSequence>)> = videos.into_iter().map(|file| match ImageSequence::detect(&file) {
            Some(sequence) => (sequence.pattern.clone(), Some(sequence)),
            None => (file, None)
        }).collect();
        if let Some(fps) = opts.image_sequence_fps {
            if !(fps > 0.0 && fps.is_finite()) {
                log::error!("Invalid --image-sequence-fps value {}.", fps);
                std::process::exit(2);
            }
        }
        if let Some(mut preset) = opts.preset {
            if !preset.is_empty() {
                if preset.starts_with('{') { preset = preset.replace('\'', "\""); }
                *open_preset = if preset.starts_with('{') {
                    preset.clone()
                } else {
                    std::fs::read_to_string(std::fs::canonicalize(&preset).unwrap_or_else(|_| preset.clone().into()).to_string_lossy().to_string()).unwrap_or_default()
                };
                presets.push(preset);
            }
        }

        if let Some(open) = opts.open {
            if !open.is_empty() {
                let path = std::path::PathBuf::from(&open);
                *open_file = if path.is_relative() {
                    std::fs::canonicalize(&path).unwrap_or_else(|_| path).to_string_lossy().to_string()
                } else {
                    open
                };
                return false;
            }
        }

        let action = files_action();
        if action != FilesAction::Render {
            // As they were given, like files dropped on the app's window: it finds the image sequences and what a .gyroflow file is
            *open_files = absolute_paths;
            *add_to_queue = action == FilesAction::AddToQueue;
            return false;
        }

        for file in videos.iter().map(|(file, sequence)| sequence.as_ref().map_or(file, |x| &x.first_frame)).chain(lens_profiles.iter()) {
            if !std::path::Path::new(&file).exists() {
                log::error!("File {} doesn't exist.", file);
                std::process::exit(2);
            }
        }
        let mut watching = opts.watch.as_ref().map(|x| !x.is_empty()).unwrap_or_default();

        if !watching {
            if lens_profiles.len() > 1 {
                log::error!("More than one lens profile!");
                std::process::exit(2);
            }
            if videos.is_empty() {
                log::error!("No videos provided!");
                std::process::exit(2);
            }

            log::info!("Videos: {:?}", videos.iter().map(|x| &x.0).collect::<Vec<_>>());
            if !lens_profiles.is_empty() { log::info!("Lens profiles: {:?}", lens_profiles); }
            if !presets.is_empty() { log::info!("Presets: {:?}", presets); }
        }

        let m = MultiProgress::new();
        m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
        let sty = ProgressStyle::with_template("[{bar:50.cyan/blue}] {pos:>5}/{len:5} {eta:11} {prefix:.magenta}\x1B[37;1m{msg}\x1B[0m")
            .unwrap()
            .with_key("eta", |state: &ProgressState, w: &mut dyn std::fmt::Write| write!(w, "ETA {:.1}s", state.eta().as_secs_f64()).unwrap())
            .progress_chars("#>-");

        // let spinner = ["⠋","⠙","⠹","⠸","⠼","⠴","⠦","⠧","⠇","⠏"];
        // let spinner = ["◜","◠","◝","◞","◡","◟"];
        let spinner = [
            "⢀⠀","⡀⠀","⠄⠀","⢂⠀","⡂⠀","⠅⠀","⢃⠀","⡃⠀","⠍⠀","⢋⠀","⡋⠀","⠍⠁","⢋⠁","⡋⠁","⠍⠉","⠋⠉","⠋⠉","⠉⠙","⠉⠙","⠉⠩","⠈⢙","⠈⡙","⢈⠩","⡀⢙","⠄⡙","⢂⠩","⡂⢘","⠅⡘",
            "⢃⠨","⡃⢐","⠍⡐","⢋⠠","⡋⢀","⠍⡁","⢋⠁","⡋⠁","⠍⠉","⠋⠉","⠋⠉","⠉⠙","⠉⠙","⠉⠩","⠈⢙","⠈⡙","⠈⠩","⠀⢙","⠀⡙","⠀⠩","⠀⢘","⠀⡘","⠀⠨","⠀⢐","⠀⡐","⠀⠠","⠀⢀","⠀⡀"
        ];

        let pbh0 = m.add(ProgressBar::new(1)); pbh0.set_style(ProgressStyle::with_template("{msg}").unwrap()); pbh0.set_message(" ");
        let pbh = m.add(ProgressBar::new(1)); pbh.set_style(ProgressStyle::with_template("{spinner:.green} {msg:73} Elapsed: {elapsed_precise}").unwrap().tick_strings(&spinner)); pbh.set_message("Queue"); pbh.enable_steady_tick(std::time::Duration::from_millis(70));

        log::set_max_level(log::LevelFilter::Info);

        let time = Instant::now();
        let mut queue_printed = false;
        let render_failed = std::cell::Cell::new(false);

        let stab = Arc::new(StabilizationManager::default());
        stab.lens_profile_db.write().load_all();

        let mut queue = RenderQueue::new(stab.clone());

        rendering::init_log();
        if let Some((name, _list_name)) = gyroflow_core::gpu::initialize_contexts() {
            rendering::set_gpu_type_from_name(&name);
        }
        let mut additional_data = setup_defaults(&stab, &mut queue);
        if let Some(suffix) = opts.suffix {
            queue.default_suffix = QString::from(suffix);
        }
        if opts.no_gpu_decoding {
            stab.set_gpu_decoding(false);
        }

        if let Some(rendering_device) = opts.rendering_device {
            rendering::set_gpu_type_from_name(&rendering_device);
        } else if let Some(rendering_device) = settings::try_get("renderingDevice") {
            rendering::set_gpu_type_from_name(&rendering_device.as_str().unwrap_or_default());
        }


        if let Some(mut outp) = opts.out_params {
            outp = outp.replace('\'', "\"");
            gyroflow_core::util::merge_json(additional_data.get_mut("output").unwrap(), &serde_json::from_str(&outp).expect("Invalid json"));
        }
        if let Some(mut x) = opts.sync_params {
            x = x.replace('\'', "\"");
            gyroflow_core::util::merge_json(additional_data.get_mut("synchronization").unwrap(), &serde_json::from_str(&x).expect("Invalid json"));
        } else if let Some(preset) = presets.first() {
            let content = if preset.starts_with('{') { preset.clone() } else { std::fs::read_to_string(preset).expect("Reading preset file") };
            if let Ok(parsed_preset) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(sync) = parsed_preset.get("synchronization") {
                    gyroflow_core::util::merge_json(additional_data.get_mut("synchronization").unwrap(), sync);
                }
            }
        }

        if opts.optical_correction.is_some() || opts.ignore_file_motion || opts.optical_per_frame || opts.optical_tracking.is_some() {
            // In the synchronization settings: they reach every job like autosync's, and presets can have them too
            let sync = additional_data.get_mut("synchronization").unwrap();
            sync["do_optical_correction"] = true.into();
            if let Some(strength) = opts.optical_correction {
                sync["optical_correction_strength"] = (strength / 100.0).clamp(0.0, 1.0).into();
            }
            if opts.optical_per_frame {
                sync["optical_correction_per_frame"] = true.into();
            }
            if let Some(method) = &opts.optical_tracking {
                let Some(method) = gyroflow_core::gyro_source::TrackingMethod::from_name(method) else {
                    let expected = if gyroflow_core::gyro_source::TrackingMethod::Gmflow.available() { "\"klt\", \"dis\" or \"gmflow\"" } else { "\"klt\" or \"dis\" (\"gmflow\" isn't available in this build)" };
                    log::error!("Invalid --optical-tracking value {}. Expected {}.", method, expected);
                    std::process::exit(2);
                };
                sync["optical_tracking"] = method.name().into();
            }
            if opts.ignore_file_motion {
                sync["ignore_file_motion"] = true.into();
            }
        }

        let export_metadata_fields = serde_json::from_str(
            &opts.export_metadata_fields.unwrap_or(
                "{ 'original':   { 'quaternion': true, 'euler_angles': true, 'gyroscope': true, 'accelerometer': true },
                   'stabilized': { 'quaternion': true, 'euler_angles': true },
                   'zooming':    { 'minimal_fovs': true, 'fovs': true, 'focal_length': true } }".into()
            ).replace('\'', "\"")
        ).expect("Invalid json");

        queue.set_parallel_renders(opts.parallel_renders.max(1));
        queue.set_when_done(opts.when_done);
        let suffix = format!("{}.", queue.default_suffix);

        if opts.export_project > 0 {
            queue.export_project = opts.export_project;
        }
        if let Some(export_metadata) = opts.export_metadata {
            if !export_metadata.is_empty() {
                if let Some((opt, path)) = parse_type_and_path(&export_metadata) {
                    queue.export_metadata = Some((opt, path, export_metadata_fields));
                } else {
                    log::error!("Invalid --export-metadata value {}. Expected <type>:<path>, eg. \"3:camera.json\".", export_metadata);
                    std::process::exit(2);
                }
            }
        }
        if let Some(export_stmap) = opts.export_stmap {
            if !export_stmap.is_empty() {
                if let Some((opt, path)) = parse_type_and_path(&export_stmap) {
                    queue.export_stmap = Some((opt, path));
                } else {
                    log::error!("Invalid --export-stmap value {}. Expected <type>:<path>, eg. \"1:C:/stmaps/\".", export_stmap);
                    std::process::exit(2);
                }
            }
        }

        let mut pbs = HashMap::<u32, ProgressBar>::new();

        let queue = RefCell::new(queue);
        let queue_ptr = unsafe { qmetaobject::QObjectPinned::new(&queue).get_or_create_cpp_object() };

        if let Some(watch) = opts.watch {
            if let Err(e) = watch_folder(watch, |path| {
                if !path.contains(&suffix) {
                    log::info!("New file detected: {}", path);
                    let extensions = [ "mp4", "mov", "mxf", "mkv", "webm", "insv", "gyroflow", "png", "exr", "dng", "braw", "crm" ];
                    let ext = std::path::Path::new(&path).extension().map(|x| x.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
                    if extensions.contains(&ext.as_str()) {
                        let queue = unsafe { &mut *queue.as_ptr() };
                        let additional_data2 = additional_data.to_string();
                        qmetaobject::single_shot(std::time::Duration::from_millis(1), move || {
                            queue.add_file(path_to_url(&path), String::new(), additional_data2.clone());
                        });
                    }
                }
            }) {
                // Nothing is being watched and nothing was queued, so the event loop would just hang forever
                log::error!("{}", e);
                std::process::exit(1);
            }
            watching = true;
        }

        unsafe {
            let q = queue.borrow();
            connect!(queue_ptr, q, status_changed, || {
                let queue = &mut *queue.as_ptr();
                // log::info!("Status: {}", q.status.to_string());

                if !watching && queue.status.to_string() == "stopped" && queue.get_pending_count() == 0 && queue.get_active_render_count() == 0 {
                    cpp!(unsafe [] { qApp->quit(); });
                }
            });
            connect!(queue_ptr, q, render_progress, |job_id: &u32, _progress: &f64, current_frame: &usize, total_frames: &usize, _finished: &bool, _start_time: &f64, _is_conversion: &bool| {
                let pb = pbs.get(job_id).unwrap();
                let queue = &mut *queue.as_ptr();
                let qi = queue.queue.borrow();
                if *current_frame >= *total_frames {
                    let mut ok = true;
                    for item in qi.iter() {
                        if item.job_id == *job_id {
                            let error_string = item.error_string.to_string();
                            // A warning about the output, which is complete
                            if let Some(warning) = error_string.strip_prefix("camera_tracks:") {
                                log::warn!("[{:08x}] Not all of the camera tracks and metadata were copied to the output:\n{warning}", job_id);
                            } else {
                                ok = error_string.is_empty();
                            }
                            break;
                        }
                    }
                    if ok {
                        pb.set_message(format!("\x1B[1;32m{}\x1B[0m", pb.message())); // Green
                        if opts.stdout_progress {
                            println!("[{:08x}] Rendering completed: {}", job_id, pb.message());
                        }
                    } else {
                        pb.set_message(format!("\x1B[1;31m{}\x1B[0m", pb.message())); // Red
                        if opts.stdout_progress {
                            println!("[{:08x}] Rendering failed: {}", job_id, pb.message());
                        }
                    }
                    m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
                } else if *current_frame > 0 && m.is_hidden() {
                    pbh.set_message("Rendering:");

                    if !queue_printed {
                        log::info!("Queue:");
                        for item in qi.iter() {
                            log::info!("- [{:08x}] {} -> {}, {}, Frames: {}, Status: {:?} {}", item.job_id, item.input_file, item.display_output_path, item.export_settings, item.total_frames, item.get_status(), item.error_string);
                        }
                        queue_printed = true;
                    }

                    for item in qi.iter() {
                        if let Some(pb2) = pbs.get(&item.job_id) {
                            pb2.set_position(item.current_frame);
                            pb2.set_length(item.total_frames);
                        }
                    }
                    m.set_draw_target(indicatif::ProgressDrawTarget::stdout());
                }

                if opts.stdout_progress && *current_frame > 0 && *total_frames > 0 {
                    let pb = pbs.get(job_id).unwrap();
                    let eta = pb.eta();
                    println!("[{:08x}] Rendering progress: {}/{} frames ({:.1}%) ETA {:.1}s", job_id, current_frame, total_frames, (*current_frame as f64 / *total_frames as f64) * 100.0, eta.as_secs_f64());
                }

                pb.set_length(*total_frames as u64);
                pb.set_position(*current_frame as u64);
            });
            connect!(queue_ptr, q, processing_progress, |job_id: &u32, progress: &f64| {
                let mut any_other_in_progress = false;
                {
                    let queue = &mut *queue.as_ptr();
                    let qi = queue.queue.borrow();
                    for item in qi.iter() {
                        if item.job_id != *job_id && item.processing_progress > 0.0 && item.processing_progress < 1.0 {
                            any_other_in_progress = true;
                            break;
                        }
                    }
                }

                if *progress == 1.0 && !m.is_hidden() && !any_other_in_progress {
                    m.set_draw_target(indicatif::ProgressDrawTarget::hidden());
                    if opts.stdout_progress {
                        println!("[{:08x}] Synchronization completed", job_id);
                    }
                } else if *progress > 0.01 && *progress < 1.0 && m.is_hidden() {
                    pbh.set_message("Synchronizing:");
                    m.set_draw_target(indicatif::ProgressDrawTarget::stdout());
                }

                if opts.stdout_progress && *progress > 0.01 && *progress < 1.0 {
                    println!("[{:08x}] Synchronization progress: {:.1}%", job_id, progress * 100.0);
                }

                let pb = pbs.get(job_id).unwrap();
                if *progress < 0.999 {
                    pb.set_length(100);
                    pb.set_position((*progress * 100.0).round() as u64);
                }
            });
            connect!(queue_ptr, q, convert_format, |job_id: &u32, format: &QString, supported: &QString, _candidate: &QString| {
                render_failed.set(true);
                log::error!("[{:08x}] Pixel format {} is not supported. Supported are: {}", job_id, format.to_string(), supported.to_string());
            });
            connect!(queue_ptr, q, error, |job_id: &u32, text: &QString, arg: &QString, _callback: &QString| {
                if opts.overwrite && text.to_string().starts_with("file_exists:") {
                    let queue = &mut *queue.as_ptr();
                    queue.reset_job(*job_id);
                    log::warn!("[{:08x}] File exists, overwriting: {}", job_id, text.to_string().strip_prefix("file_exists:").unwrap());
                    return;
                }
                render_failed.set(true);
                log::error!("[{:08x}] Error: {}", job_id, text.to_string().replace("%1", &arg.to_string()));
            });
            connect!(queue_ptr, q, added, |job_id: &u32| {
                let queue = &mut *queue.as_ptr();
                let fname = queue.get_job_output_filename(*job_id).to_string();

                if let Some(stab) = queue.get_stab_for_job(*job_id) {
                    if let Some(processing_device) = opts.processing_device {
                        stab.set_device(processing_device as i32);
                    } else if let Some(processing_device) = settings::try_get("processingDeviceIndex").and_then(|x| x.as_u64()) {
                        stab.set_device(processing_device as i32);
                    }
                }

                //log::info!("[{:08x}] Job added: {}", job_id, fname);
                let pb = m.add(ProgressBar::new(1));
                pb.set_style(sty.clone());
                pb.set_message(fname);
                pbs.insert(*job_id, pb);
            });
            connect!(queue_ptr, q, processing_done, |job_id: &u32, by_preset: &bool| {
                let queue = &mut *queue.as_ptr();

                // A file that failed to load never made it into the queue, it only needs to be released below,
                // otherwise a single unreadable file would stall the whole queue forever
                if let Some(stab) = queue.get_stab_for_job(*job_id) {
                    log::info!("[{:08x}] Processing done", job_id);

                    if let Some(file) = lens_profiles.first() {
                        // Apply lens profile
                        log::info!("Loading lens profile {}", file);
                        stab.load_lens_profile(file).expect("Loading lens profile");
                        stab.recompute_blocking();
                    }

                    let fname = queue.get_job_output_filename(*job_id).to_string();
                    if let Some(pb) = pbs.get(job_id) { pb.set_message(fname); }
                }

                queue.jobs_added.remove(job_id);

                let mut applying_preset = false;

                if queue.jobs_added.is_empty() {
                    // All jobs added and completed processing

                    if !by_preset {
                        // Apply presets
                        for preset in &presets {
                            log::info!("Applying preset {}", preset);
                            if preset.starts_with('{') {
                                queue.apply_to_all(preset.clone(), additional_data.to_string(), 0);
                                applying_preset = true;
                            } else if let Ok(data) = std::fs::read_to_string(preset) {
                                queue.apply_to_all(data, additional_data.to_string(), 0);
                                applying_preset = true;
                            }
                        }
                    }
                    if !watching {
                        lens_profiles.clear(); // Apply lens profiles only once
                        presets.clear();
                    }

                    if !applying_preset {
                        qmetaobject::single_shot(std::time::Duration::from_millis(500), move || {
                            queue.start(); // Start the rendering queue
                        });
                    }
                }
            });
        }

        if !watching {
            let mut queue = queue.borrow_mut();
            let gyro_file = opts.gyro_file.map(|file| {
                let path = std::path::PathBuf::from(&file);
                if path.is_relative() {
                    std::fs::canonicalize(&path).unwrap_or_else(|_| path).to_string_lossy().to_string()
                } else {
                    file.clone()
                }
            }).unwrap_or_default();
            for (file, sequence) in &videos {
                let mut additional_data = additional_data.clone();
                if let Some(sequence) = sequence {
                    // As the GUI asks for it: the frame rate the frames record, otherwise the last one entered
                    let fps = opts.image_sequence_fps
                        .or_else(|| Some(rendering::image_sequence_frame_rate(&path_to_url(&sequence.first_frame))).filter(|x| *x > 0.0))
                        .unwrap_or_else(|| settings::get_f64("imageSequenceFps", 30.0));
                    log::info!("Image sequence {} from frame {} at {} fps", file, sequence.start, fps);
                    additional_data["image_sequence_start"] = sequence.start.into();
                    additional_data["image_sequence_fps"] = fps.into();
                }
                queue.add_file(path_to_url(file), path_to_url(&gyro_file), additional_data.to_string());
            }
            if queue.jobs_added.is_empty() {
                // Nothing was queued, so `processing_done` will never fire, the queue would never start and the event loop would hang forever
                log::error!("None of the input files could be added to the render queue.");
                std::process::exit(1);
            }
        }

        // Run the event loop
        cpp!(unsafe [] {
            int argc = 0;
            if (!globalApp) globalApp = new QCoreApplication(argc, nullptr);
            globalApp->exec();
            delete globalApp;
        });

        log::info!("Done in {:.3}s", time.elapsed().as_millis() as f64 / 1000.0);

        if render_failed.get() { std::process::exit(1); }
        return true;
    }

    false
}

fn detect_types(all_files: &[String]) -> (Vec<String>, Vec<String>, Vec<String>) { // -> Videos/projects, lens profiles, presets
    let mut videos = Vec::new();
    let mut lens_profiles = Vec::new();
    let mut presets = Vec::new();
    for file in all_files {
        if file.ends_with(".json") { // Lens profile
            lens_profiles.push(file.clone());
        } else if file.ends_with(".gyroflow") {
            let video_path = || -> Option<String> {
                let data = std::fs::read(file).ok()?;
                let obj: serde_json::Value = serde_json::from_slice(&data).ok()?;
                Some(obj.get("videofile")?.as_str()?.to_string())
            }().unwrap_or_default();

            if video_path.is_empty() { // It's a preset
                presets.push(file.clone());
            } else {
                videos.push(file.clone());
            }
        } else {
            videos.push(file.clone());
        }
    }
    (videos, lens_profiles, presets)
}

/// An image sequence among the input files: its frames as FFmpeg's image2 demuxer reads them (`A001_%06d.dng`), and the number
/// and path of the first one
struct ImageSequence {
    pattern: String,
    start: usize,
    first_frame: String,
}
impl ImageSequence {
    /// The image sequence of PNG, JPEG, EXR or DNG images `file` is: as the GUI finds it (`VideoArea.qml:detectImageSequence`), a
    /// frame numbered like the 4 files after it, which the sequence starts with. Or the frames' pattern (`%06d`, `FramePath`), with
    /// the lowest one there
    fn detect(file: &str) -> Option<Self> {
        use gyroflow_core::filesystem::FramePath;
        let (stem, ext) = file.rsplit_once('.')?;
        if !["png", "jpg", "exr", "dng"].iter().any(|x| ext.eq_ignore_ascii_case(x)) { return None; }

        // FFmpeg's start_number is an int
        let numbers = 0..=i32::MAX as usize;
        if let Some(frames) = FramePath::parse(file) {
            let folder = std::path::Path::new(file).parent()?.to_string_lossy().to_string();
            let start = frames.find(&numbers, &path_to_url(&folder), &std::sync::atomic::AtomicBool::new(false))?.into_iter().find(|x| x.1)?.0;
            return Some(Self { pattern: file.to_owned(), start, first_frame: frames.frame(start) });
        }
        let prefix = stem.trim_end_matches(|x: char| x.is_ascii_digit());
        let digits = &stem[prefix.len()..];
        let start = digits.parse::<usize>().ok().filter(|x| numbers.contains(x))?;
        // A % in the rest of the path is one for FFmpeg too
        let pattern = format!("{}%0{}d.{ext}", prefix.replace('%', "%%"), digits.len());
        let frames = FramePath::parse(&pattern)?;
        if !(start + 1..start + 5).all(|n| std::path::Path::new(&frames.frame(n)).exists()) { return None; }
        Some(Self { pattern, start, first_frame: file.to_owned() })
    }
}

fn parse_type_and_path(value: &str) -> Option<(usize, String)> { // "3:camera.json" -> (3, "camera.json")
    let (opt, path) = value.split_once(':')?;
    let opt = opt.parse::<usize>().ok()?;
    if path.is_empty() { return None; }
    Some((opt, path.to_string()))
}

fn setup_defaults(stab: &Arc<StabilizationManager>, queue: &mut RenderQueue) -> serde_json::Value {
    use gyroflow_core::settings;
    let codecs = [
        "H.264/AVC",
        "H.265/HEVC",
        "ProRes",
        "DNxHD",
        "CineForm",
        "EXR Sequence",
        "PNG Sequence",
        "AV1",
    ];

    // Default settings - project file will override this

    match settings::get_u64("croppingMode", 1) {
        0 => stab.set_adaptive_zoom(0.0), // No zooming
        1 => stab.set_adaptive_zoom(settings::get_f64("adaptiveZoom", 4.0)),
        2 => stab.set_adaptive_zoom(-1.0), // Static zoom
        _ => { }
    }
    stab.set_lens_correction_amount(settings::get_f64("correctionAmount", 1.0));
    let smoothing_method = settings::get_u64("smoothingMethod", 1) as usize;
    let smoothing_method_prefix = format!("smoothing-{}-", smoothing_method);
    stab.set_smoothing_method(smoothing_method);
    for (k, v) in gyroflow_core::settings::get_all() {
        if k.starts_with(&smoothing_method_prefix) {
            if let Some(v) = v.as_f64() {
                stab.set_smoothing_param(k.strip_prefix(&smoothing_method_prefix).unwrap(), v);
            }
        }
    }

    // TODO: set more params from `settings`

    stab.set_gpu_decoding(settings::get_bool("gpudecode", true));

    queue.default_suffix = QString::from(settings::get_str("defaultSuffix", "_stabilized"));

    let codec = (settings::get_u64("defaultCodec", 0) as usize).min(codecs.len() - 1);
    let codec_name = codecs[codec];

    let audio_codecs = ["AAC", "PCM (s16le)", "PCM (s16be)", "PCM (s24le)", "PCM (s24be)", "Copy"];
    let interpolations = ["Bilinear", "Bicubic", "Lanczos4", "EWA: RobidouxSharp", "EWA: Robidoux", "EWA: Mitchell", "EWA: Catmull-Rom"];

    // Sync and export settings
    serde_json::json!({
        "output": {
            "codec":          codec_name,
            "codec_options":  "",
            // "output_path":    "C:/test.mp4",
            // "output_width":   3840,
            // "output_height":  2160,
            // "bitrate":        150,
            "use_gpu":        settings::get_u64(&format!("exportGpu-{}", codec), 1) > 0,
            "audio":          settings::get_bool("exportAudio", true),
            "pixel_format":   "",

            // Advanced
            "encoder_options":       settings::get_str(&format!("encoderOptions-{}", codec), ""),
            "metadata":              { "comment": settings::get_str("metadataComment", "") },
            "keyframe_distance":     settings::get_u64("keyframeDistance", 1),
            "preserve_other_tracks": settings::get_bool("preserveOtherTracks", false),
            "pad_with_black":        settings::get_bool("padWithBlack", false),
            "export_trims_separately":settings::get_bool("exportTrimsSeparately", false),
            "audio_codec":           audio_codecs.get(settings::get_u64("audioCodec", 0) as usize).unwrap_or(&"AAC"),
            "interpolation":         interpolations.get(settings::get_u64("interpolationMethod", 2) as usize).unwrap_or(&"Lanczos4"),
        },
        "synchronization": {
            "initial_offset":     0,
            "initial_offset_inv": false,
            "search_size":        5,
            "calc_initial_fast":  false,
            "max_sync_points":    5,
            "every_nth_frame":    1,
            "time_per_syncpoint": 1,
            "of_method":          2,
            "offset_method":      3,
            "auto_sync_points":   true,
        }
    })
}

// TODO: replace with `notify` crate
fn watch_folder<F: FnMut(String)>(path: String, cb: F) -> Result<(), String> {
    if path.is_empty() { return Err("The watch folder path is empty.".to_string()); }
    match std::fs::metadata(&path) {
        Err(e) => { return Err(format!("Unable to access the watch folder {}: {}", path, e)); },
        Ok(md) if !md.is_dir() => { return Err(format!("The watch path is not a folder: {}", path)); },
        Ok(_) => { }
    }

    let path_q = QString::from(path.as_str());
    let func: Box<dyn FnMut(String)> = Box::new(cb);
    let cb_ptr = Box::into_raw(func);
    let watched_count = cpp!(unsafe [path_q as "QString", cb_ptr as "TraitObject2"] -> i32 as "int" {
        int argc = 0;
        if (!globalApp) globalApp = new QCoreApplication(argc, nullptr);

        auto w = new QFileSystemWatcher();
        auto existing = new QStringList();
        // A file is only complete once its size stopped changing for a few consecutive checks and
        // nothing wrote to it for a while - otherwise a file that is still being copied into the
        // watched folder gets picked up half written
        auto paths = new QMap<QString, QMap<QString, QPair<qint64, int> > >();
        auto t = new QTimer();
        QObject::connect(t, &QTimer::timeout, [=] {
            const int stableChecks = 2; // consecutive checks (1s apart) with an unchanged size
            const int minAgeSecs = 3;   // and nothing written to the file for at least this long
            bool anyWatching = false;
            for (const auto &file : paths->keys()) {
                auto &paths2 = (*paths)[file];
                for (const auto &path : paths2.keys()) {
                    anyWatching = true;
                    QFile f(path);
                    if (f.open(QFile::ReadOnly)) {
                        auto size = f.size();
                        f.close();
                        // Negative if the timestamp is in the future, eg. clock skew on a network share
                        auto age = QFileInfo(path).lastModified().secsTo(QDateTime::currentDateTime());
                        auto entry = paths2.value(path);
                        if (entry.first != size) {
                            entry = QPair<qint64, int>(size, 0); // Still being written to
                        } else if (size > 0 && (age >= minAgeSecs || age < 0)) {
                            entry.second++;
                        }
                        if (entry.second >= stableChecks) {
                            rust!(Rust_Gyroflow_cli_watch [cb_ptr: *mut dyn FnMut(String) as "TraitObject2", path: QString as "QString"] {
                                let mut cb = unsafe { Box::from_raw(cb_ptr) };
                                cb(path.to_string());
                                let _ = Box::into_raw(cb); // leak again so it doesn't get deleted here
                            });

                            existing->append(path);
                            paths2.remove(path);
                        } else {
                            paths2[path] = entry;
                        }
                    }
                }
            }
            if (!anyWatching) {
                t->stop();
            }
        });

        int failedCount = 0;
        // The root folder itself, QDirIterator only reports its contents
        if (!w->addPath(QFileInfo(path_q).absoluteFilePath())) failedCount++;

        QDirIterator it(path_q, QDirIterator::Subdirectories);
        while (it.hasNext()) {
            it.next();
            auto i = it.fileInfo();
            // "." would be the already added parent folder, and addPath fails on duplicates
            if (i.fileName() == "." || i.fileName() == "..") continue;
            if (i.isDir() && !w->addPath(i.absoluteFilePath())) failedCount++;
            if (i.isFile()) existing->append(i.absoluteFilePath());
        }
        QObject::connect(w, &QFileSystemWatcher::directoryChanged, [=](const QString &file) {
            auto &paths2 = (*paths)[file];

            QStringList watchedDirs; // Filled lazily, only to tell "already watched" apart from an actual failure
            for (const auto &i : QDir(file).entryInfoList(QDir::NoDotAndDotDot | QDir::AllEntries | QDir::Readable)) {
                if (i.fileName() == "..") continue;
                if (i.isDir() && !w->addPath(i.absoluteFilePath())) {
                    if (watchedDirs.isEmpty()) watchedDirs = w->directories();
                    QString failedPath = i.absoluteFilePath();
                    if (!watchedDirs.contains(failedPath)) {
                        rust!(Rust_Gyroflow_cli_watch_subfolder_failed [failedPath: QString as "QString"] {
                            log::warn!("Unable to watch the new subfolder {}, files added there will be ignored.", failedPath.to_string());
                        });
                    }
                }
                if (i.isFile() && !existing->contains(i.absoluteFilePath()))
                    paths2.insert(i.absoluteFilePath(), QPair<qint64, int>(0, 0));
            }
            if (w->directories().isEmpty()) {
                rust!(Rust_Gyroflow_cli_watch_gone [path_q: QString as "QString"] {
                    log::error!("{} is not being watched anymore (deleted or unmounted?), no new files will be processed.", path_q.to_string());
                });
            }
            t->start(1000);
        });

        if (failedCount > 0) {
            rust!(Rust_Gyroflow_cli_watch_partial [failedCount: i32 as "int"] {
                log::warn!("{} subfolder(s) couldn't be watched, files added there will be ignored.{}", failedCount,
                    if cfg!(target_os = "linux") { " You may need to increase `fs.inotify.max_user_watches`." } else { "" });
            });
        }

        int count = (int)w->directories().size();
        if (count == 0) {
            // Nothing references the Rust callback anymore after this, so the caller can safely take it back
            delete t;
            delete w;
            delete existing;
            delete paths;
        }
        return count;
    });

    if watched_count <= 0 {
        drop(unsafe { Box::from_raw(cb_ptr) }); // The C++ side was torn down, don't leak the callback
        return Err(format!("Unable to watch the folder {}. It may be inaccessible, or the system limit of watched folders was reached.", path));
    }

    log::info!("Watching {} folder(s) in {}, waiting for new files...", watched_count, path);
    Ok(())
}
