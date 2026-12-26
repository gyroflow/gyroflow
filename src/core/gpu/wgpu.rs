// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright © 2021-2022 Adrian <adrian.eddy at gmail>

use std::borrow::Cow;
use std::sync::atomic::{ AtomicUsize, Ordering::SeqCst };
use wgpu::Adapter;
use wgpu::BufferUsages;
use wgpu::util::DeviceExt;
use parking_lot::{ RwLock, Mutex };
use crate::gpu::{ BufferDescription, Buffers, BufferSource };
use crate::stabilization::KernelParams;
use crate::stabilization::distortion_models::DistortionModel;
use super::wgpu_interop::*;

#[derive(Debug)]
pub enum WgpuError {
    RequestDevice(wgpu::RequestDeviceError),
    ParamCheck,
    NoAvailableAdapter,
    /// The CUDA device of this UUID has no Vulkan adapter (see `WgpuWrapper::cuda_adapter`)
    NoAdapterForCudaDevice(String),
    /// Input and output wgpu resources belong to different devices/queues, or were mixed with incompatible native handles
    DeviceMismatch,
    /// Caller-provided wgpu texture or buffer does not satisfy format, dimension, alignment, or usage requirements
    InvalidBuffer(String),
}

enum PipelineType {
    None,
    Render(wgpu::RenderPipeline),
    Compute(wgpu::ComputePipeline)
}

pub struct WgpuWrapper  {
    staging_buffer: Option<wgpu::Buffer>,
    buf_matrices: Option<wgpu::Buffer>,
    buf_params: Option<wgpu::Buffer>,
    buf_mesh_data: Option<wgpu::Buffer>,
    buf_drawing: Option<wgpu::Buffer>,

    in_texture: TextureHolder,
    out_texture: TextureHolder,

    pipeline: PipelineType,
    bind_group: Option<wgpu::BindGroup>,

    queue: wgpu::Queue,
    pub device: wgpu::Device,

    pixel_format: wgpu::TextureFormat,
    padded_out_stride: u32,
    in_size: u64,
    out_size: u64,
    params_size: u64,
    drawing_size: u64,
}
impl Drop for WgpuWrapper {
    fn drop(&mut self) {
        // We need to delete all texture references and then call device.poll() to actually release them properly
        self.staging_buffer = None;
        self.buf_matrices = None;
        self.buf_params = None;
        self.buf_mesh_data = None;
        self.buf_drawing = None;
        self.in_texture = TextureHolder::default();
        self.out_texture = TextureHolder::default();
        self.pipeline = PipelineType::None;
        self.bind_group = None;

        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
    }
}

/// The backends of `INSTANCE`. Not OpenGL on Windows: an OpenGL instance loads the OpenGL driver of every GPU, and on a
/// PC with an NVIDIA and an AMD GPU the AMD one crashed the app at the start, in that (inferred: it takes the other
/// driver's per-thread context for its own). Every such GPU has a Vulkan or DX12 driver too, and for one with only
/// OpenGL there's `GL_INSTANCE`
#[cfg(target_os = "windows")]
const BACKENDS: wgpu::Backends = wgpu::Backends::VULKAN.union(wgpu::Backends::DX12);
#[cfg(not(target_os = "windows"))]
const BACKENDS: wgpu::Backends = wgpu::Backends::all();

fn instance_with(backends: wgpu::Backends) -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    wgpu::Instance::new(desc)
}

lazy_static::lazy_static! {
    static ref INSTANCE: Mutex<wgpu::Instance> = Mutex::new(instance_with(BACKENDS));
    static ref ADAPTERS: RwLock<Vec<Adapter>> = RwLock::new(Vec::new());
    static ref ADAPTER: AtomicUsize = AtomicUsize::new(0);
}
/// OpenGL, made only when `INSTANCE` has no GPU adapter (see `BACKENDS`). Not in `lazy_static!`: it puts the `cfg` on
/// the type it makes but not on that type's impls, which then fail to build elsewhere
#[cfg(target_os = "windows")]
static GL_INSTANCE: std::sync::LazyLock<Mutex<wgpu::Instance>> = std::sync::LazyLock::new(|| Mutex::new(instance_with(wgpu::Backends::GL)));

const EXCLUSIONS: &[&'static str] = &["Microsoft Basic Render Driver"];

impl WgpuWrapper {
    pub fn list_devices() -> Vec<String> {
        if ADAPTERS.read().is_empty() {
            let devices = std::panic::catch_unwind(|| -> Vec<Adapter> {
                let usable = |all: Vec<Adapter>| all.into_iter().filter(|x| !EXCLUSIONS.iter().any(|e| x.get_info().name.contains(e)));
                let adapters: Vec<Adapter> = usable(pollster::block_on(INSTANCE.lock().enumerate_adapters(BACKENDS))).collect();
                #[cfg(target_os = "windows")]
                if !adapters.iter().any(|a| a.get_info().device_type != wgpu::DeviceType::Cpu) {
                    return adapters.into_iter().chain(usable(pollster::block_on(GL_INSTANCE.lock().enumerate_adapters(wgpu::Backends::GL)))).collect();
                }
                adapters
            });
            match devices {
                Ok(devices) => { *ADAPTERS.write() = devices; },
                Err(e) => {
                    if let Some(s) = e.downcast_ref::<&str>() {
                        log::error!("Failed to initialize wgpu {}", s);
                    } else if let Some(s) = e.downcast_ref::<String>() {
                        log::error!("Failed to initialize wgpu {}", s);
                    } else {
                        log::error!("Failed to initialize wgpu {:?}", e);
                    }
                }
            }
        }

        ADAPTERS.read().iter().map(|x| { let x = x.get_info(); format!("{} ({:?})", x.name, x.backend) }).collect()
    }

    pub fn set_device(index: usize) -> Option<()> {
        let mut i = 0;
        for a in ADAPTERS.read().iter() {
            if i == index {
                let info = a.get_info();
                log::debug!("WGPU adapter ({i}): {:?}", &info);

                ADAPTER.store(i, SeqCst);
                return Some(());
            }
            i += 1;
        }
        None
    }
    pub fn get_info() -> Option<String> {
        let lock = ADAPTERS.read();
        if let Some(ref adapter) = lock.get(ADAPTER.load(SeqCst)) {
            let info = adapter.get_info();
            Some(format!("{} ({:?})", info.name, info.backend))
        } else {
            None
        }
    }

    /// The adapter for compute work besides the rendering, like the optical analysis' tracking: the one of the processing
    /// device `selected` (its index in `GPU_LIST`) when it has one - a wgpu entry, numbered as the rendering numbers them
    /// (`StabilizationManager::update_device`), or an OpenCL one of a GPU that has a wgpu adapter too - else the
    /// high-performance one. Always one of `ADAPTERS`, so a GPU is the same adapter every time, also one of two GPUs of a
    /// kind. None without a GPU, or with only a software one
    pub fn compute_adapter(selected: Option<usize>) -> Option<Adapter> {
        if ADAPTERS.read().is_empty() { Self::list_devices(); }
        let (entry, first_wgpu) = {
            let devices = crate::stabilization::GPU_LIST.read();
            (selected.and_then(|i| devices.get(i).cloned()), devices.iter().position(|d| d.starts_with("[wgpu]")))
        };
        let adapters = ADAPTERS.read();
        let same = entry.and_then(|entry| {
            if entry.starts_with("[wgpu]") {
                let a = adapters.get(selected?.checked_sub(first_wgpu?)?)?;
                let info = a.get_info();
                (entry == format!("[wgpu] {} ({:?})", info.name, info.backend)).then_some(a)
            } else if entry.starts_with("[OpenCL]") {
                // Listed as "<platform> <device name>: <version>": the whole name, not one it starts with ("RTX 4070" of
                // an "RTX 4070 Ti")
                adapters.iter().find(|a| { let name = a.get_info().name; !name.is_empty() && entry.contains(&format!(" {name}: ")) })
            } else {
                None
            }
        }).filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu);
        // Else the one `request_adapter` picks for high performance: by the type, in the order of the backends
        same.or_else(|| [wgpu::DeviceType::DiscreteGpu, wgpu::DeviceType::IntegratedGpu, wgpu::DeviceType::Other, wgpu::DeviceType::VirtualGpu].iter()
            .find_map(|t| adapters.iter().find(|a| a.get_info().device_type == *t))).cloned()
    }

    /// The Vulkan adapter of the GPU of the thread's CUDA context: the CUDA memory can only be shared with a device of
    /// that GPU (see `wgpu_interop_cuda`), never of another. One of `ADAPTERS`, or else of all the instance's, as those
    /// may be just the one adapter of `initialize_context`, while a host renders on each GPU, on a thread per GPU
    /// (Premiere's export, Resolve). None when no Vulkan adapter is that GPU (in TCC mode, or without a Vulkan driver),
    /// for `wgpu_interop_cuda::through_host`
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub fn cuda_adapter() -> Option<Adapter> {
        use super::wgpu_interop_cuda::{ current_device_uuid, vulkan_device_uuid, uuid_string };
        // Per GPU, also without one, so a render doesn't list the adapters on every frame
        static FOUND: Mutex<Vec<([u8; 16], Option<Adapter>)>> = Mutex::new(Vec::new());

        let uuid = current_device_uuid()?;
        let mut found = FOUND.lock();
        if let Some((_, adapter)) = found.iter().find(|(u, _)| *u == uuid) {
            return adapter.clone();
        }
        let is_it = |a: &Adapter| vulkan_device_uuid(a) == Some(uuid);
        // The read lock released before the instance's: `initialize_context` takes them the other way round
        let listed = ADAPTERS.read().iter().find(|a| is_it(a)).cloned();
        let adapter = listed.or_else(|| pollster::block_on(INSTANCE.lock().enumerate_adapters(wgpu::Backends::VULKAN)).into_iter().find(|a| is_it(a)));
        match &adapter {
            Some(a) => log::info!("CUDA device {}: {:?}", uuid_string(&uuid), a.get_info()),
            None => log::warn!("CUDA device {} has no Vulkan adapter, its frames go through the host memory", uuid_string(&uuid)),
        }
        found.push((uuid, adapter.clone()));
        adapter
    }

    pub fn initialize_context() -> Option<(String, String)> {
        let instance = INSTANCE.lock();

        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        };
        let adapter = pollster::block_on(instance.request_adapter(&options)).ok();
        #[cfg(target_os = "windows")]
        let adapter = if adapter.as_ref().is_some_and(|a| a.get_info().device_type != wgpu::DeviceType::Cpu) {
            adapter
        } else {
            pollster::block_on(GL_INSTANCE.lock().request_adapter(&options)).ok().or(adapter)
        };
        let adapter = adapter?;
        let info = adapter.get_info();
        log::debug!("WGPU adapter: {:?}", &info);
        if info.device_type == wgpu::DeviceType::Cpu {
            return None;
        }

        let name = info.name.clone();
        let list_name = format!("[wgpu] {} ({:?})", info.name, info.backend);

        ADAPTERS.write().push(adapter);
        ADAPTER.store(ADAPTERS.read().len() - 1, SeqCst);

        Some((name, list_name))
    }

    pub fn new(params: &KernelParams, wgpu_format: (wgpu::TextureFormat, &str, bool), distortion_model: DistortionModel, digital_lens: Option<DistortionModel>, buffers: &Buffers, mut drawing_len: usize) -> Result<Self, WgpuError> {
        let max_matrix_count = 16 * if (params.flags & 16) == 16 { params.width } else { params.height } as usize;

        if params.height < 4 || params.output_height < 4 || buffers.input.size.0 < 16 || buffers.input.size.2 < 16 || buffers.output.size.0 < 16 || buffers.output.size.2 < 16 || params.width > 16384 || params.output_width > 16384 {
            return Err(WgpuError::ParamCheck);
        }

        let output_height = buffers.output.size.1 as i32;
        let output_stride = buffers.output.size.2 as i32;

        let in_size = (buffers.input.size.2 * buffers.input.size.1) as wgpu::BufferAddress;
        let out_size = (buffers.output.size.2 * buffers.output.size.1) as wgpu::BufferAddress;
        let params_size = (max_matrix_count * std::mem::size_of::<f32>()) as wgpu::BufferAddress;

        let drawing_enabled = (params.flags & 8) == 8;

        validate_wgpu_buffer(&buffers.input, wgpu_format.0, true)?;
        validate_wgpu_buffer(&buffers.output, wgpu_format.0, false)?;

        let external_ctx = extract_external_wgpu_context(buffers)?;
        let adapter = if external_ctx.is_some() {
            None
        } else {
            let adapter_initialized = ADAPTERS.read().get(ADAPTER.load(SeqCst)).is_some();
            if !adapter_initialized { Self::initialize_context(); }

            match &buffers.input.data {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                BufferSource::CUDABuffer { .. } => Some(Self::cuda_adapter().ok_or_else(|| {
                    WgpuError::NoAdapterForCudaDevice(super::wgpu_interop_cuda::current_device_uuid().map(|x| super::wgpu_interop_cuda::uuid_string(&x)).unwrap_or_default())
                })?),
                _ => ADAPTERS.read().get(ADAPTER.load(SeqCst)).cloned()
            }
        };

        if external_ctx.is_some() || adapter.is_some() {
            if let Some(ref adapter) = adapter {
                log::debug!("WGPU initializing adapter: {:?}", adapter.get_info());
            }
            let (device, queue) = match &buffers.input.data {
                _ if external_ctx.is_some() => {
                    let (ext_device, ext_queue) = external_ctx.unwrap();
                    (ext_device.clone(), ext_queue.clone())
                },
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                BufferSource::Metal { command_queue, .. } |
                BufferSource::MetalBuffer { command_queue, .. } if !(*command_queue).is_null() => {
                    let adapter = adapter.as_ref().unwrap();
                    unsafe {
                        use objc2::rc::Retained;
                        use objc2::runtime::ProtocolObject;
                        use objc2_metal::*;
                        use wgpu::hal::api::Metal;

                        let mtl_cq: Retained<ProtocolObject<dyn MTLCommandQueue>> =
                            Retained::retain(*command_queue as *mut ProtocolObject<dyn MTLCommandQueue>).unwrap();
                        let mtl_dev = mtl_cq.device();

                        let max_buffer_bits = if cfg!(any(target_os = "android", target_os = "ios")) { 29 } else { 31 };
                        let max_storage_buffer_bits = if cfg!(any(target_os = "android", target_os = "ios")) { 27 } else { 31 };

                        let adapter_limits = adapter.limits();
                        let mut limits = wgpu::Limits::default().using_resolution(adapter_limits.clone());

                        limits.max_storage_buffers_per_shader_stage = 6.min(adapter_limits.max_storage_buffers_per_shader_stage);
                        limits.max_storage_textures_per_shader_stage = 4.min(adapter_limits.max_storage_textures_per_shader_stage);
                        limits.max_buffer_size = ((1 << max_buffer_bits) - 1).min(adapter_limits.max_buffer_size);
                        limits.max_storage_buffer_binding_size = ((1 << max_storage_buffer_bits) - 1+5).min(adapter_limits.max_storage_buffer_binding_size);

                        adapter.create_device_from_hal(wgpu::hal::OpenDevice::<Metal> {
                            device: <Metal as wgpu::hal::Api>::Device::device_from_raw(mtl_dev, wgpu::Features::empty(), &limits),
                            queue: <Metal as wgpu::hal::Api>::Queue::queue_from_raw(mtl_cq, 1.0)
                        }, &wgpu::DeviceDescriptor {
                            label: None,
                            required_features: wgpu::Features::empty(),
                            required_limits: limits,
                            memory_hints: wgpu::MemoryHints::Performance,
                            trace: wgpu::Trace::Off,
                            experimental_features: wgpu::ExperimentalFeatures::disabled(),
                            ..Default::default()
                        }).map_err(|e| WgpuError::RequestDevice(e))?
                    }
                },
                _ => {
                    let adapter = adapter.as_ref().unwrap();
                    let max_buffer_bits = if cfg!(any(target_os = "android", target_os = "ios")) { 29 } else { 31 };
                    let max_storage_buffer_bits = if cfg!(any(target_os = "android", target_os = "ios")) { 27 } else { 31 };
                    let adapter_limits = adapter.limits();

                    let mut limits = wgpu::Limits::default().using_resolution(adapter_limits.clone());

                    limits.max_storage_buffers_per_shader_stage = 6.min(adapter_limits.max_storage_buffers_per_shader_stage);
                    limits.max_storage_textures_per_shader_stage = 4.min(adapter_limits.max_storage_textures_per_shader_stage);
                    limits.max_buffer_size = ((1 << max_buffer_bits) - 1).min(adapter_limits.max_buffer_size);
                    limits.max_storage_buffer_binding_size = ((1 << max_storage_buffer_bits) - 1+5).min(adapter_limits.max_storage_buffer_binding_size);

                    // An integrated GPU's memory is the system's: with Performance, each device (one per wrapper) reserves
                    // large blocks of it, several GB with a few wrappers per thread
                    let memory_hints = if adapter.get_info().device_type == wgpu::DeviceType::IntegratedGpu { wgpu::MemoryHints::MemoryUsage } else { wgpu::MemoryHints::Performance };

                    let mut result = Err(WgpuError::NoAvailableAdapter);
                    for _ in 0..4 {
                        let device = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                            label: None,
                            required_features: wgpu::Features::empty(),
                            required_limits: limits.clone(),
                            memory_hints: memory_hints.clone(),
                            trace: wgpu::Trace::Off,
                            experimental_features: wgpu::ExperimentalFeatures::disabled(),
                            ..Default::default()
                        }));
                        if let Err(e) = &device {
                            let e_str = format!("{e:?}");
                            let re = regex::Regex::new("FailedLimit \\{ name: \"(.*?)\", requested: [0-9]+, allowed: ([0-9]+)").unwrap();
                            if let Some(captures) = re.captures(&e_str) {
                                log::debug!("Catching wgpu limit error: {e_str}");
                                let (_, [name, allowed]) = captures.extract();
                                match name {
                                    "max_storage_buffers_per_shader_stage"  => { limits.max_storage_buffers_per_shader_stage  = allowed.parse().unwrap(); continue; },
                                    "max_storage_textures_per_shader_stage" => { limits.max_storage_textures_per_shader_stage = allowed.parse().unwrap(); continue; },
                                    "max_buffer_size"                       => { limits.max_buffer_size                       = allowed.parse().unwrap(); continue; },
                                    "max_storage_buffer_binding_size"       => { limits.max_storage_buffer_binding_size       = allowed.parse().unwrap(); continue; },
                                    _ => { }
                                }
                            }
                        }
                        result = device.map_err(|e| WgpuError::RequestDevice(e));
                        break;
                    }
                    result?
                }
            };

            if external_ctx.is_none() {
                device.on_uncaptured_error(std::sync::Arc::new(|e| {
                    log::error!("Uncaptured device error: {e:?}");
                }));
            }

            let mut kernel = include_str!("wgpu_undistort.wgsl").to_string();
            //let mut kernel = std::fs::read_to_string("D:/programowanie/projekty/Rust/gyroflow/src/core/gpu/wgpu_undistort.wgsl").unwrap();

            let mut lens_model_functions = distortion_model.wgsl_functions().to_string();
            let default_digital_lens = "fn digital_undistort_point(uv: vec2<f32>) -> vec2<f32> { return uv; }
                                        fn digital_distort_point  (uv: vec2<f32>) -> vec2<f32> { return uv; }";
            lens_model_functions.push_str(digital_lens.as_ref().map(|x| x.wgsl_functions()).unwrap_or(default_digital_lens));
            kernel = kernel.replace("LENS_MODEL_FUNCTIONS;", &lens_model_functions);
            kernel = kernel.replace("SCALAR", wgpu_format.1);
            // The partial correction's 2D polish is for a lens with terms that aren't radial only: the others' solve along
            // the ray's radius is the answer, and their kernel compiles without it
            if !distortion_model.has_non_radial_terms() {
                while let Some(pos) = kernel.find("{non_radial}") {
                    kernel.replace_range(pos..kernel.find("{/non_radial}").unwrap() + 13, "");
                }
            }

            if !drawing_enabled {
                drawing_len = 16;
            }

            let backend = adapter.as_ref().map(|a| a.get_info().backend);
            let in_texture = init_texture(&device, backend, &buffers.input, wgpu_format.0, true);
            let out_texture = init_texture(&device, backend, &buffers.output, wgpu_format.0, false);

            let uses_textures = in_texture.wgpu_texture.is_some();
            if uses_textures {
                while let Some(pos) = kernel.find("{buffer_input}") {
                    kernel.replace_range(pos..kernel.find("{/buffer_input}").unwrap() + 15, "");
                }
            } else {
                while let Some(pos) = kernel.find("{texture_input}") {
                    kernel.replace_range(pos..kernel.find("{/texture_input}").unwrap() + 16, "");
                }
            }
            // log::info!("Using kernel: {kernel}");

            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                source: wgpu::ShaderSource::Wgsl(Cow::Owned(kernel)),
                label: None
            });

            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as i32;
            let padding = (align - output_stride % align) % align;
            let padded_out_stride = output_stride + padding;
            let staging_size = padded_out_stride * output_height;

            let staging_buffer = if matches!(buffers.output.data, BufferSource::Cpu { .. }) {
                Some(device.create_buffer(&wgpu::BufferDescriptor { size: staging_size as u64, usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST, label: None, mapped_at_creation: false }))
            } else {
                None
            };
            let buf_matrices  = device.create_buffer(&wgpu::BufferDescriptor { size: params_size, usage: BufferUsages::STORAGE | BufferUsages::COPY_DST, label: None, mapped_at_creation: false });
            let buf_params = device.create_buffer(&wgpu::BufferDescriptor { size: std::mem::size_of::<KernelParams>() as u64, usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST, label: None, mapped_at_creation: false });
            let buf_drawing = device.create_buffer(&wgpu::BufferDescriptor { size: drawing_len as u64, usage: BufferUsages::STORAGE | BufferUsages::COPY_DST, label: None, mapped_at_creation: false });
            let buf_coeffs  = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&crate::stabilization::COEFFS), usage: wgpu::BufferUsages::STORAGE });
            let buf_mesh_data = device.create_buffer(&wgpu::BufferDescriptor { size: (crate::gyro_source::splines::MAX_BUFFER_SIZE * std::mem::size_of::<f32>()).max(4096) as _, usage: BufferUsages::STORAGE | BufferUsages::COPY_DST, label: None, mapped_at_creation: false });

            let bind_group_layout = if uses_textures {
                let sample_type = match wgpu_format.1 {
                    "f32" => wgpu::TextureSampleType::Float { filterable: false },
                    "u32" => wgpu::TextureSampleType::Uint,
                    _ => { log::error!("Unknown texture scalar: {:?}", wgpu_format); wgpu::TextureSampleType::Float { filterable: false } }
                };
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    entries: &[
                        wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<KernelParams>() as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(params_size as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new((crate::stabilization::COEFFS.len() * std::mem::size_of::<f32>()) as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(4096) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(drawing_len as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                    ],
                    label: None,
                })
            } else {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    entries: &[
                        wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<KernelParams>() as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(params_size as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new((crate::stabilization::COEFFS.len() * std::mem::size_of::<f32>()) as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(4096) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 4, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(drawing_len as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(in_size as _) }, count: None },
                        wgpu::BindGroupLayoutEntry { binding: 6, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(out_size as _) }, count: None },
                    ],
                    label: None,
                })
            };

            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&bind_group_layout)],
                immediate_size: 0
            });

            let compilation_options = wgpu::PipelineCompilationOptions {
                constants: &[
                    ("100", params.interpolation     as f64),
                    ("101", params.pix_element_count as f64),
                    ("102", params.bytes_per_pixel   as f64),
                    ("103", params.flags             as f64),
                ],
                ..Default::default()
            };

            let pipeline = if uses_textures {
                PipelineType::Render(device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: None,
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("undistort_vertex"),
                        buffers: &[],
                        compilation_options: compilation_options.clone(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
                        entry_point: Some("undistort_fragment"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: wgpu_format.0,
                            blend: None,
                            write_mask: wgpu::ColorWrites::default(),
                        })],
                        compilation_options,
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleStrip,
                        ..wgpu::PrimitiveState::default()
                    },
                    multiview_mask: None,
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    cache: Default::default()
                }))
            } else {
                PipelineType::Compute(device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    module: &shader,
                    entry_point: Some("undistort_compute"),
                    label: None,
                    layout: Some(&pipeline_layout),
                    compilation_options,
                    cache: Default::default()
                }))
            };

            let bind_group = match &pipeline {
                PipelineType::None => None,
                PipelineType::Render(p) => {
                    Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &p.get_bind_group_layout(0),
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: buf_params.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: buf_matrices.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 2, resource: buf_coeffs.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 3, resource: buf_mesh_data.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 4, resource: buf_drawing.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&in_texture.wgpu_texture.as_ref().unwrap().create_view(&wgpu::TextureViewDescriptor::default())) },
                        ],
                    }))
                },
                PipelineType::Compute(p) => {
                    Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &p.get_bind_group_layout(0),
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: buf_params.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: buf_matrices.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 2, resource: buf_coeffs.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 3, resource: buf_mesh_data.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 4, resource: buf_drawing.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 5, resource: in_texture.wgpu_buffer.as_ref().unwrap().as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 6, resource: out_texture.wgpu_buffer.as_ref().unwrap().as_entire_binding() },
                        ],
                    }))
                }
            };

            Ok(Self {
                device,
                queue,
                staging_buffer,
                out_texture,
                in_texture,
                buf_matrices: Some(buf_matrices),
                buf_params: Some(buf_params),
                buf_drawing: Some(buf_drawing),
                buf_mesh_data: Some(buf_mesh_data),
                bind_group,
                pipeline,
                in_size,
                out_size,
                params_size,
                drawing_size: drawing_len as u64,
                pixel_format: wgpu_format.0,
                padded_out_stride: padded_out_stride as u32
            })
        } else {
            Err(WgpuError::NoAvailableAdapter)
        }
    }

    pub fn undistort_image(&self, buffers: &mut Buffers, itm: &crate::stabilization::FrameTransform, drawing_buffer: &[u8]) -> bool {
        let matrices = bytemuck::cast_slice(&itm.matrices);

        let in_size = (buffers.input.size.2 * buffers.input.size.1) as u64;
        let out_size = (buffers.output.size.2 * buffers.output.size.1) as u64;
        if self.in_size  != in_size  { log::error!("Buffer size mismatch! {} vs {}", self.in_size,  in_size);  return false; }
        if self.out_size != out_size { log::error!("Buffer size mismatch! {} vs {}", self.out_size, out_size); return false; }

        if let Err(e) = validate_wgpu_buffer(&buffers.input, self.pixel_format, true) {
            log::error!("Invalid wgpu input buffer: {e:?}");
            return false;
        }
        if let Err(e) = validate_wgpu_buffer(&buffers.output, self.pixel_format, false) {
            log::error!("Invalid wgpu output buffer: {e:?}");
            return false;
        }

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });

        let _temp_texture = handle_input_texture(&self.device, &buffers.input, &self.queue, &mut encoder, &self.in_texture, self.pixel_format, self.padded_out_stride);

        if self.params_size < matrices.len() as u64    { log::error!("Buffer size mismatch! {} vs {}", self.params_size, matrices.len()); return false; }

        self.queue.write_buffer(self.buf_matrices.as_ref().unwrap(), 0, matrices);
        self.queue.write_buffer(self.buf_params.as_ref().unwrap(), 0, bytemuck::bytes_of(&itm.kernel_params));
        if !drawing_buffer.is_empty() {
            if self.drawing_size < drawing_buffer.len() as u64 { log::error!("Buffer size mismatch! {} vs {}", self.drawing_size, drawing_buffer.len()); return false; }
            self.queue.write_buffer(self.buf_drawing.as_ref().unwrap(), 0, drawing_buffer);
        }
        if !itm.mesh_data.is_empty() {
            if self.buf_mesh_data.is_none() || (self.buf_mesh_data.as_ref().unwrap().size() as usize * 4) < itm.mesh_data.len() { log::error!("Buffer size mismatch buf_mesh_data! {} vs {}", self.buf_mesh_data.as_ref().unwrap().size() * 4, itm.mesh_data.len()); return false; }
            self.queue.write_buffer(self.buf_mesh_data.as_ref().unwrap(), 0, bytemuck::cast_slice(&itm.mesh_data));
        }

        match &self.pipeline {
            PipelineType::None => { },
            PipelineType::Compute(p) => {
                let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
                cpass.set_pipeline(p);
                cpass.set_bind_group(0, self.bind_group.as_ref(), &[]);
                cpass.dispatch_workgroups((buffers.output.size.0 as f32 / 8.0).ceil() as u32, (buffers.output.size.1 as f32 / 8.0).ceil() as u32, 1);
            },
            PipelineType::Render(p) => {
                let view = self.out_texture.wgpu_texture.as_ref().unwrap().create_view(&wgpu::TextureViewDescriptor::default());
                let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None
                    })],
                    multiview_mask: None,
                    depth_stencil_attachment: None,
                });
                rpass.set_pipeline(p);
                rpass.set_bind_group(0, self.bind_group.as_ref(), &[]);
                rpass.draw(0..6, 0..1);
            }
        }

        let _temp_texture2 = handle_output_texture(&self.device, &buffers.output, &self.queue, &mut encoder, &self.out_texture, self.pixel_format, self.staging_buffer.as_ref(), self.padded_out_stride);

        let sub_index: Option<wgpu::SubmissionIndex> = self.queue.submit(Some(encoder.finish())).into();

        match &mut buffers.output.data {
            BufferSource::Cpu { buffer, .. } => {
                let buffer_slice = self.staging_buffer.as_ref().unwrap().slice(..);
                let (sender, receiver) = futures_intrusive::channel::shared::oneshot_channel();
                buffer_slice.map_async(wgpu::MapMode::Read, move |v| sender.send(v).unwrap());

                let _ = self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });

                if let Some(Ok(())) = pollster::block_on(receiver.receive()) {
                    if let Ok(data) = buffer_slice.get_mapped_range() {
                        if self.padded_out_stride == buffers.output.size.2 as u32 {
                            // Fast path
                            (&mut buffer[..buffers.output.size.1 * buffers.output.size.2]).copy_from_slice(data.as_ref());
                        } else {
                            // data.as_ref()
                            //     .chunks(self.padded_out_stride as usize)
                            //     .zip(output.chunks_mut(buffers.output_size.2))
                            //     .for_each(|(src, dest)| {
                            //         dest.copy_from_slice(&src[0..buffers.output_size.2]);
                            //     });
                            use rayon::prelude::{ ParallelSliceMut, ParallelSlice };
                            use rayon::iter::{ ParallelIterator, IndexedParallelIterator };
                            data.as_ref()
                                .par_chunks(self.padded_out_stride as usize)
                                .zip(buffer.par_chunks_mut(buffers.output.size.2))
                                .for_each(|(src, dest)| {
                                    dest.copy_from_slice(&src[0..buffers.output.size.2]);
                                });
                        }

                        // We have to make sure all mapped views are dropped before we unmap the buffer.
                        drop(data);
                    }
                    self.staging_buffer.as_ref().unwrap().unmap();
                } else {
                    // TODO change to Result
                    log::error!("failed to run compute on wgpu!");
                    return false;
                }
            }
            _ => { handle_output_texture_post(&self.device, &buffers.output, &self.out_texture, self.pixel_format, sub_index); }
        }

        true
    }
}

fn extract_wgpu_device_queue<'a>(source: &'a BufferSource<'a>) -> Option<(&'a wgpu::Device, &'a wgpu::Queue)> {
    match source {
        BufferSource::WgpuTexture { device, queue, .. } |
        BufferSource::WgpuBuffer  { device, queue, .. } => Some((device, queue)),
        _ => None,
    }
}

fn extract_external_wgpu_context<'a>(buffers: &'a Buffers<'a>) -> Result<Option<(&'a wgpu::Device, &'a wgpu::Queue)>, WgpuError> {
    let in_ctx = extract_wgpu_device_queue(&buffers.input.data);
    let out_ctx = extract_wgpu_device_queue(&buffers.output.data);
    match (in_ctx, out_ctx) {
        (Some((in_dev, in_q)), Some((out_dev, out_q))) => {
            if in_dev != out_dev || in_q != out_q {
                return Err(WgpuError::DeviceMismatch);
            }
            Ok(Some((in_dev, in_q)))
        },
        (Some(ctx), None) => {
            if !matches!(buffers.output.data, BufferSource::Cpu { .. }) {
                return Err(WgpuError::DeviceMismatch);
            }
            Ok(Some(ctx))
        },
        (None, Some(ctx)) => {
            if !matches!(buffers.input.data, BufferSource::Cpu { .. }) {
                return Err(WgpuError::DeviceMismatch);
            }
            Ok(Some(ctx))
        },
        (None, None) => Ok(None),
    }
}

fn validate_wgpu_buffer(buf: &BufferDescription, format: wgpu::TextureFormat, is_in: bool) -> Result<(), WgpuError> {
    let side = if is_in { "input" } else { "output" };
    match &buf.data {
        BufferSource::WgpuTexture { texture, .. } => {
            if texture.format() != format {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuTexture {side} format mismatch: expected {format:?}, got {:?}",
                    texture.format()
                )));
            }
            if !is_in && !buf.texture_copy {
                if texture.width() != buf.size.0 as u32 || texture.height() != buf.size.1 as u32 {
                    return Err(WgpuError::InvalidBuffer(format!(
                        "WgpuTexture output size {}x{} must match {}x{} when texture_copy is false",
                        texture.width(), texture.height(), buf.size.0, buf.size.1
                    )));
                }
            } else if texture.width() < buf.size.0 as u32 || texture.height() < buf.size.1 as u32 {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuTexture {side} size {}x{} is smaller than required {}x{}",
                    texture.width(), texture.height(), buf.size.0, buf.size.1
                )));
            }
            let required_usage = match (is_in, buf.texture_copy) {
                (true,  false) => wgpu::TextureUsages::TEXTURE_BINDING,
                (true,  true)  => wgpu::TextureUsages::COPY_SRC,
                (false, false) => wgpu::TextureUsages::RENDER_ATTACHMENT,
                (false, true)  => wgpu::TextureUsages::COPY_DST,
            };
            if !texture.usage().contains(required_usage) {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuTexture {side} missing required usage {required_usage:?} (has {:?})",
                    texture.usage()
                )));
            }
        },
        BufferSource::WgpuBuffer { buffer, .. } => {
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize;
            if buf.size.2 % align != 0 {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuBuffer {side} stride {} must be a multiple of COPY_BYTES_PER_ROW_ALIGNMENT ({align})",
                    buf.size.2
                )));
            }
            let required_size = (buf.size.2 * buf.size.1) as u64;
            if buffer.size() < required_size {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuBuffer {side} size {} is smaller than required {required_size}",
                    buffer.size()
                )));
            }
            let required_usage = if is_in { wgpu::BufferUsages::COPY_SRC } else { wgpu::BufferUsages::COPY_DST };
            if !buffer.usage().contains(required_usage) {
                return Err(WgpuError::InvalidBuffer(format!(
                    "WgpuBuffer {side} missing required usage {required_usage:?} (has {:?})",
                    buffer.usage()
                )));
            }
        },
        _ => { }
    }
    Ok(())
}

fn is_source_supported(source: &BufferSource) -> bool {
    match source {
        BufferSource::None           => false,
        BufferSource::Cpu     { .. } => true,
        BufferSource::OpenGL  { .. } => false,
        #[cfg(target_os = "windows")]
        BufferSource::DirectX11 { .. } => true,
        #[cfg(feature = "use-opencl")]
        BufferSource::OpenCL  { .. } => false,
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        BufferSource::Vulkan  { .. } => true,
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        BufferSource::CUDABuffer{ .. } => true,
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        BufferSource::Metal { .. } | BufferSource::MetalBuffer { .. } => true,
        BufferSource::WgpuTexture { .. } | BufferSource::WgpuBuffer { .. } => true,
    }
}

pub fn is_buffer_supported(buffers: &Buffers) -> bool {
    if !is_source_supported(&buffers.input.data) || !is_source_supported(&buffers.output.data) {
        return false;
    }
    let in_ext = extract_wgpu_device_queue(&buffers.input.data).is_some();
    let out_ext = extract_wgpu_device_queue(&buffers.output.data).is_some();
    if in_ext && !out_ext && !matches!(buffers.output.data, BufferSource::Cpu { .. }) {
        return false;
    }
    if out_ext && !in_ext && !matches!(buffers.input.data, BufferSource::Cpu { .. }) {
        return false;
    }
    true
}

#[cfg(all(test, any(target_os = "windows", target_os = "linux")))]
mod tests {
    use super::*;
    use super::super::wgpu_interop_cuda::{ current_device_uuid, vulkan_device_uuid };

    /// Premiere's export renders on every GPU, and `ADAPTERS` were the one adapter `initialize_context` picked, of
    /// another GPU than a render thread's CUDA device: the device's adapter is found among all of the instance's, and
    /// never one of another GPU, which can't import the CUDA memory. Needs an NVIDIA GPU:
    /// `cargo test --lib cuda_adapter -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an NVIDIA GPU"]
    fn cuda_adapter_of_a_gpu_missing_from_the_adapters() {
        let _cuda = unsafe {
            let lib = libloading::Library::new(if cfg!(windows) { "nvcuda.dll" } else { "libcuda.so.1" }).expect("the CUDA driver");
            let init: unsafe extern "C" fn(u32) -> i32 = *lib.get(b"cuInit\0").unwrap();
            assert_eq!(init(0), 0, "cuInit");
            lib
        };
        let uuid = current_device_uuid().expect("the CUDA device's UUID");

        let all = pollster::block_on(INSTANCE.lock().enumerate_adapters(wgpu::Backends::all()));
        *ADAPTERS.write() = all.into_iter().filter(|a| vulkan_device_uuid(a) != Some(uuid)).collect();
        println!("Adapters: {:?}", ADAPTERS.read().iter().map(|a| { let i = a.get_info(); format!("{} ({:?})", i.name, i.backend) }).collect::<Vec<_>>());

        let adapter = WgpuWrapper::cuda_adapter().expect("the CUDA device's Vulkan adapter");
        println!("Found: {:?}", adapter.get_info());
        assert_eq!(vulkan_device_uuid(&adapter), Some(uuid));
    }
}

#[cfg(test)]
mod wgpu_native_tests {
    use super::*;
    use crate::StabilizationManager;
    use crate::stabilization::{ PixelType, RGBA8, RGBA16 };

    fn create_test_device_queue() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = instance_with(BACKENDS);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        })).ok()?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("test-external-device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            ..Default::default()
        })).ok()?;
        Some((device, queue))
    }

    fn make_test_manager(w: usize, h: usize) -> StabilizationManager {
        let mgr = StabilizationManager::default();
        mgr.set_size(w, h);
        mgr.set_output_size(w, h);
        {
            let mut params = mgr.params.write();
            params.fov = 0.85;
            params.video_rotation = 7.5;
            params.fps = 30.0;
            params.frame_count = 10;
            params.duration_ms = 333.33;
        }
        mgr.recompute_undistortion();
        mgr
    }

    fn make_pattern_rgba8(w: usize, h: usize, seed: u8) -> Vec<u8> {
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                data[i]     = ((x * 5 + seed as usize) % 256) as u8;
                data[i + 1] = ((y * 7 + seed as usize) % 256) as u8;
                data[i + 2] = (((x ^ y) * 3 + seed as usize) % 256) as u8;
                data[i + 3] = 255;
            }
        }
        data
    }

    fn make_pattern_rgba16(w: usize, h: usize, seed: u16) -> Vec<u8> {
        let mut pixels = vec![0u16; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                pixels[i]     = ((x * 97 + y * 13 + seed as usize) % 65535) as u16;
                pixels[i + 1] = ((y * 131 + x * 7 + seed as usize) % 65535) as u16;
                pixels[i + 2] = (((x ^ y) * 53 + seed as usize) % 65535) as u16;
                pixels[i + 3] = 65535;
            }
        }
        bytemuck::cast_slice(&pixels).to_vec()
    }

    fn read_wgpu_buffer(device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::Buffer, size: usize) -> Vec<u8> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-readback"),
            size: size as u64,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        encoder.copy_buffer_to_buffer(src, 0, &staging, 0, size as u64);
        queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = futures_intrusive::channel::shared::oneshot_channel();
        slice.map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        pollster::block_on(rx.receive()).unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap().to_vec();
        staging.unmap();
        data
    }

    fn read_wgpu_texture(device: &wgpu::Device, queue: &wgpu::Queue, tex: &wgpu::Texture, w: usize, h: usize, stride: usize) -> Vec<u8> {
        assert_eq!(stride % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as usize, 0);
        let size = stride * h;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test-tex-readback"),
            size: size as u64,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride as u32), rows_per_image: None } },
            wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        );
        queue.submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = futures_intrusive::channel::shared::oneshot_channel();
        slice.map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        pollster::block_on(rx.receive()).unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap().to_vec();
        staging.unmap();
        data
    }

    fn run_cpu_reference<T: PixelType>(mgr: &StabilizationManager, w: usize, h: usize, stride: usize, input: &[u8]) -> Vec<u8> {
        let mut in_buf = input.to_vec();
        let mut out_buf = vec![0u8; stride * h];
        let mut buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::Cpu { buffer: &mut in_buf }, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::Cpu { buffer: &mut out_buf }, ..Default::default() },
        };
        let info = mgr.process_pixels::<T>(0, Some(0), &mut buffers).expect("CPU-backed wgpu reference should succeed");
        assert_eq!(info.backend, "wgpu");
        out_buf
    }

    fn create_texture_with_data(device: &wgpu::Device, queue: &wgpu::Queue, w: usize, h: usize, stride: usize, format: wgpu::TextureFormat, usage: wgpu::TextureUsages, data: Option<&[u8]>) -> wgpu::Texture {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            texture_binding_view_dimension: None,
            view_formats: &[],
        });
        if let Some(bytes) = data {
            queue.write_texture(
                tex.as_image_copy(),
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride as u32), rows_per_image: None },
                wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            );
        }
        tex
    }

    #[test]
    fn wgpu_texture_zero_copy_matches_cpu() {
        let Some((device, queue)) = create_test_device_queue() else { return; };
        let (w, h) = (64, 48); // 64 * 4 = 256 B (RGBA8), 64 * 8 = 512 B (RGBA16)

        // RGBA16
        {
            let stride = w * 8;
            let input = make_pattern_rgba16(w, h, 1);
            let mgr_ref = make_test_manager(w, h);
            let expected = run_cpu_reference::<RGBA16>(&mgr_ref, w, h, stride, &input);
            assert_ne!(expected, input, "test transform should modify pixels");

            let in_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, Some(&input));
            let out_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, None);

            let mgr = make_test_manager(w, h);
            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &in_tex, device: &device, queue: &queue }, texture_copy: false, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &out_tex, device: &device, queue: &queue }, texture_copy: false, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA16>(0, Some(0), &mut buffers).expect("WgpuTexture RGBA16 should succeed");
            assert_eq!(info.backend, "wgpu");
            let actual = read_wgpu_texture(&device, &queue, &out_tex, w, h, stride);
            assert_eq!(actual, expected, "WgpuTexture RGBA16 output must match Cpu->Cpu wgpu output");
        }

        // RGBA8
        {
            let stride = w * 4;
            let input = make_pattern_rgba8(w, h, 3);
            let mgr_ref = make_test_manager(w, h);
            let expected = run_cpu_reference::<RGBA8>(&mgr_ref, w, h, stride, &input);

            let in_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, Some(&input));
            let out_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, None);

            let mgr = make_test_manager(w, h);
            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &in_tex, device: &device, queue: &queue }, texture_copy: false, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &out_tex, device: &device, queue: &queue }, texture_copy: false, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA8>(0, Some(0), &mut buffers).expect("WgpuTexture RGBA8 should succeed");
            assert_eq!(info.backend, "wgpu");
            let actual = read_wgpu_texture(&device, &queue, &out_tex, w, h, stride);
            assert_eq!(actual, expected, "WgpuTexture RGBA8 output must match Cpu->Cpu wgpu output");
        }
    }

    #[test]
    fn wgpu_texture_copy_matches_cpu() {
        let Some((device, queue)) = create_test_device_queue() else { return; };
        let (w, h) = (64, 48);
        let stride = w * 8;
        let mgr_ref = make_test_manager(w, h);
        let mgr = make_test_manager(w, h);

        // Two frames with swapped textures to ensure texture_copy works without recreating bindings
        for seed in [11u16, 29u16] {
            let input = make_pattern_rgba16(w, h, seed);
            let expected = run_cpu_reference::<RGBA16>(&mgr_ref, w, h, stride, &input);

            let in_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST, Some(&input));
            let out_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC, None);

            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &in_tex, device: &device, queue: &queue }, texture_copy: true, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &out_tex, device: &device, queue: &queue }, texture_copy: true, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA16>(0, Some(0), &mut buffers).expect("WgpuTexture (texture_copy) should succeed");
            assert_eq!(info.backend, "wgpu");
            let actual = read_wgpu_texture(&device, &queue, &out_tex, w, h, stride);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn wgpu_buffer_matches_cpu() {
        let Some((device, queue)) = create_test_device_queue() else { return; };
        let (w, h) = (64, 48);

        // RGBA16 with swapped buffers across frames
        {
            let stride = w * 8; // 512 B (multiple of 256)
            let mgr_ref = make_test_manager(w, h);
            let mgr = make_test_manager(w, h);

            for seed in [5u16, 42u16] {
                let input = make_pattern_rgba16(w, h, seed);
                let expected = run_cpu_reference::<RGBA16>(&mgr_ref, w, h, stride, &input);

                let in_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: None,
                    contents: &input,
                    usage: BufferUsages::COPY_SRC,
                });
                let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: (stride * h) as u64,
                    usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });

                let mut buffers = Buffers {
                    input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &in_buf, device: &device, queue: &queue }, ..Default::default() },
                    output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &out_buf, device: &device, queue: &queue }, ..Default::default() },
                };
                let info = mgr.process_pixels::<RGBA16>(0, Some(0), &mut buffers).expect("WgpuBuffer RGBA16 should succeed");
                assert_eq!(info.backend, "wgpu");
                let actual = read_wgpu_buffer(&device, &queue, &out_buf, stride * h);
                assert_eq!(actual, expected);
            }
        }

        // RGBA8
        {
            let stride = w * 4; // 256 B (multiple of 256)
            let input = make_pattern_rgba8(w, h, 9);
            let mgr_ref = make_test_manager(w, h);
            let expected = run_cpu_reference::<RGBA8>(&mgr_ref, w, h, stride, &input);

            let in_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: &input,
                usage: BufferUsages::COPY_SRC,
            });
            let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (stride * h) as u64,
                usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });

            let mgr = make_test_manager(w, h);
            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &in_buf, device: &device, queue: &queue }, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &out_buf, device: &device, queue: &queue }, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA8>(0, Some(0), &mut buffers).expect("WgpuBuffer RGBA8 should succeed");
            assert_eq!(info.backend, "wgpu");
            let actual = read_wgpu_buffer(&device, &queue, &out_buf, stride * h);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn wgpu_mixed_cpu_and_wgpu_matches_cpu() {
        let Some((device, queue)) = create_test_device_queue() else { return; };
        let (w, h) = (64, 48);
        let stride = w * 8;
        let input = make_pattern_rgba16(w, h, 7);
        let mgr_ref = make_test_manager(w, h);
        let expected = run_cpu_reference::<RGBA16>(&mgr_ref, w, h, stride, &input);

        // Cpu -> WgpuBuffer
        {
            let mut in_cpu = input.clone();
            let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: (stride * h) as u64,
                usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let mgr = make_test_manager(w, h);
            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::Cpu { buffer: &mut in_cpu }, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &out_buf, device: &device, queue: &queue }, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA16>(0, Some(0), &mut buffers).expect("Cpu -> WgpuBuffer should succeed");
            assert_eq!(info.backend, "wgpu");
            let actual = read_wgpu_buffer(&device, &queue, &out_buf, stride * h);
            assert_eq!(actual, expected);
        }

        // WgpuTexture -> Cpu
        {
            let in_tex = create_texture_with_data(&device, &queue, w, h, stride, wgpu::TextureFormat::Rgba16Uint, wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, Some(&input));
            let mut out_cpu = vec![0u8; stride * h];
            let mgr = make_test_manager(w, h);
            let mut buffers = Buffers {
                input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &in_tex, device: &device, queue: &queue }, texture_copy: false, ..Default::default() },
                output: BufferDescription { size: (w, h, stride), data: BufferSource::Cpu { buffer: &mut out_cpu }, ..Default::default() },
            };
            let info = mgr.process_pixels::<RGBA16>(0, Some(0), &mut buffers).expect("WgpuTexture -> Cpu should succeed");
            assert_eq!(info.backend, "wgpu");
            assert_eq!(out_cpu, expected);
        }
    }

    #[test]
    fn wgpu_validation_errors() {
        let Some((dev1, q1)) = create_test_device_queue() else { return; };
        let Some((dev2, q2)) = create_test_device_queue() else { return; };
        let (w, h) = (64, 48);
        let stride = w * 8;
        let fmt = RGBA16::wgpu_format().unwrap();
        let mut params = KernelParams::default();
        params.width = w as i32;
        params.height = h as i32;
        params.stride = stride as i32;
        params.output_width = w as i32;
        params.output_height = h as i32;
        params.output_stride = stride as i32;
        params.pix_element_count = 4;
        params.bytes_per_pixel = 8;

        // 1. Mismatched devices
        let t1 = create_texture_with_data(&dev1, &q1, w, h, stride, fmt.0, wgpu::TextureUsages::TEXTURE_BINDING, None);
        let t2 = create_texture_with_data(&dev2, &q2, w, h, stride, fmt.0, wgpu::TextureUsages::RENDER_ATTACHMENT, None);
        let buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &t1, device: &dev1, queue: &q1 }, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &t2, device: &dev2, queue: &q2 }, ..Default::default() },
        };
        assert!(matches!(WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &buffers, 16), Err(WgpuError::DeviceMismatch)));

        // 2. Unaligned WgpuBuffer stride (not a multiple of 256)
        let bad_stride = 48 * 8; // 384 B (not divisible by 256)
        let b_in = dev1.create_buffer(&wgpu::BufferDescriptor { label: None, size: (bad_stride * h) as u64, usage: BufferUsages::COPY_SRC, mapped_at_creation: false });
        let b_out = dev1.create_buffer(&wgpu::BufferDescriptor { label: None, size: (bad_stride * h) as u64, usage: BufferUsages::COPY_DST, mapped_at_creation: false });
        let buffers = Buffers {
            input: BufferDescription { size: (48, h, bad_stride), data: BufferSource::WgpuBuffer { buffer: &b_in, device: &dev1, queue: &q1 }, ..Default::default() },
            output: BufferDescription { size: (48, h, bad_stride), data: BufferSource::WgpuBuffer { buffer: &b_out, device: &dev1, queue: &q1 }, ..Default::default() },
        };
        assert!(matches!(WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &buffers, 16), Err(WgpuError::InvalidBuffer(_))));

        // 3. Wrong WgpuTexture format
        let wrong_fmt_tex = create_texture_with_data(&dev1, &q1, w, h, w * 4, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureUsages::TEXTURE_BINDING, None);
        let ok_out_tex = create_texture_with_data(&dev1, &q1, w, h, stride, fmt.0, wgpu::TextureUsages::RENDER_ATTACHMENT, None);
        let buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &wrong_fmt_tex, device: &dev1, queue: &q1 }, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &ok_out_tex, device: &dev1, queue: &q1 }, ..Default::default() },
        };
        assert!(matches!(WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &buffers, 16), Err(WgpuError::InvalidBuffer(_))));

        // 4. Missing required WgpuTexture usage
        let no_binding_tex = create_texture_with_data(&dev1, &q1, w, h, stride, fmt.0, wgpu::TextureUsages::COPY_SRC, None);
        let buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &no_binding_tex, device: &dev1, queue: &q1 }, texture_copy: false, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &ok_out_tex, device: &dev1, queue: &q1 }, texture_copy: false, ..Default::default() },
        };
        assert!(matches!(WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &buffers, 16), Err(WgpuError::InvalidBuffer(_))));

        // 5. Oversized output WgpuTexture when texture_copy is false
        let oversized_out_tex = create_texture_with_data(&dev1, &q1, w + 16, h, (w + 16) * 8, fmt.0, wgpu::TextureUsages::RENDER_ATTACHMENT, None);
        let buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &t1, device: &dev1, queue: &q1 }, texture_copy: false, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuTexture { texture: &oversized_out_tex, device: &dev1, queue: &q1 }, texture_copy: false, ..Default::default() },
        };
        assert!(matches!(WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &buffers, 16), Err(WgpuError::InvalidBuffer(_))));

        // 6. Cache-hit validation in undistort_image rejects a swapped undersized WgpuBuffer without panicking
        let ok_in_buf = dev1.create_buffer(&wgpu::BufferDescriptor { label: None, size: (stride * h) as u64, usage: BufferUsages::COPY_SRC, mapped_at_creation: false });
        let ok_out_buf = dev1.create_buffer(&wgpu::BufferDescriptor { label: None, size: (stride * h) as u64, usage: BufferUsages::COPY_DST, mapped_at_creation: false });
        let ok_buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &ok_in_buf, device: &dev1, queue: &q1 }, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &ok_out_buf, device: &dev1, queue: &q1 }, ..Default::default() },
        };
        let wrapper = WgpuWrapper::new(&params, fmt, DistortionModel::default(), None, &ok_buffers, 16).expect("valid WgpuBuffer wrapper");
        let small_out_buf = dev1.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256, usage: BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut bad_buffers = Buffers {
            input: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &ok_in_buf, device: &dev1, queue: &q1 }, ..Default::default() },
            output: BufferDescription { size: (w, h, stride), data: BufferSource::WgpuBuffer { buffer: &small_out_buf, device: &dev1, queue: &q1 }, ..Default::default() },
        };
        let mut itm = crate::stabilization::FrameTransform::default();
        itm.kernel_params = params;
        assert!(!wrapper.undistort_image(&mut bad_buffers, &itm, &[]));
    }
}
