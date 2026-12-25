//! Anti-aliasing and upscaling by NVIDIA's DLSS and AMD's FSR 3.1, on
//! wgpu's own D3D12 device.
//!
//! The picture is drawn at a render size (smaller than the output, or the
//! same for DLAA and FSR's native anti-aliasing), sub-pixel jittered, with
//! its depth and motion vectors; the vendor's library makes the output-size
//! picture from it and from what it kept of the frames before.
//!
//! Both libraries record into a D3D12 command list, and wgpu doesn't hand
//! out its own (wgpu-hal 29 keeps them private). So the frame is cut in
//! two around them: what wgpu recorded so far is submitted, with the
//! upscaler's inputs and output put into the states the libraries expect
//! (`transition_resources`); the libraries record into a command list of
//! ours, executed on wgpu's own queue straight after; and the rest of the
//! frame goes into a fresh encoder. One queue, so the order holds on the GPU
//! too, and the states we leave things in are the ones wgpu believes they
//! are in.
//!
//! What is handed over, as the vendors want it: colour in HDR, pre-exposed (exposure 1); depth reversed and
//! infinite (copied to an R32 float target: the libraries make their own
//! views, and a depth format's typeless resource is no use to them); motion
//! vectors in pixels at the render size, where it was less where it is, with
//! no jitter in them; and the jitter as the picture's own shift in pixels,
//! x right and y down.
//!
//! DLSS Ray Reconstruction is DLSS with a denoiser of its own: it takes the
//! frame's noisy light (rays for what surfaces mirror, shadows' kernels
//! turned each frame) with what the lit pass says of each surface beside
//! its colour (its albedos, normal, roughness, how far its reflection's ray
//! went: [`Guides`]), and makes the output from them.
//!
//! DLSS is built only where the DLSS SDK is (`DLSS_SDK`: see build.rs) and
//! wants `nvngx_dlss.dll` (Ray Reconstruction `nvngx_dlssd.dll`); FSR is loaded at run time from
//! `amd_fidelityfx_loader_dx12.dll` and `amd_fidelityfx_upscaler_dx12.dll`
//! (AMD's signed builds from the FidelityFX SDK). Both are looked for in
//! [`set_folders`]'. Where one can't be had, Ray Reconstruction falls back
//! to DLSS, DLSS to FSR and FSR to TAA, and [`news`] says so.

use std::path::PathBuf;
use std::sync::Mutex;

/// How the picture is smoothed, and at what size it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Smoothing {
    /// Not at all: each pixel as drawn, no jitter.
    Off,
    /// The renderer's own temporal anti-aliasing ([`crate::taa`]), at the
    /// output's size.
    #[default]
    Taa,
    /// NVIDIA's DLSS, drawn at the scale's size and upscaled; at
    /// [`Scale::Native`], DLAA.
    Dlss(Scale),
    /// DLSS Ray Reconstruction: DLSS denoising as it upscales, told of each
    /// surface ([`Guides`]).
    DlssRr(Scale),
    /// AMD's FSR 3.1, likewise; at [`Scale::Native`], its native
    /// anti-aliasing.
    Fsr(Scale),
}

impl Smoothing {
    /// Whether frames are jittered and added up over time.
    pub fn temporal(self) -> bool {
        self != Smoothing::Off
    }

    /// Whether a vendor's library makes the picture.
    pub fn upscaler(self) -> bool {
        matches!(self, Smoothing::Dlss(_) | Smoothing::DlssRr(_) | Smoothing::Fsr(_))
    }

    fn scale(self) -> Scale {
        match self {
            Smoothing::Dlss(scale) | Smoothing::DlssRr(scale) | Smoothing::Fsr(scale) => scale,
            _ => Scale::Native,
        }
    }
}

/// How much smaller than the output the picture is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scale {
    Native,
    #[default]
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl Scale {
    /// Each side of the output over each side drawn (AMD's numbers; DLSS
    /// chooses its own sizes, about the same).
    pub fn ratio(self) -> f32 {
        match self {
            Scale::Native => 1.0,
            Scale::Quality => 1.5,
            Scale::Balanced => 1.7,
            Scale::Performance => 2.0,
            Scale::UltraPerformance => 3.0,
        }
    }

    /// `NVSDK_NGX_PerfQuality_Value`.
    #[cfg_attr(not(all(windows, ngx)), allow(dead_code))]
    fn ngx(self) -> i32 {
        match self {
            Scale::Native => 5,
            Scale::Quality => 2,
            Scale::Balanced => 1,
            Scale::Performance => 0,
            Scale::UltraPerformance => 3,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Scale::Native => "native",
            Scale::Quality => "quality",
            Scale::Balanced => "balanced",
            Scale::Performance => "performance",
            Scale::UltraPerformance => "ultra performance",
        }
    }
}

/// The size a picture of `output` is drawn at, at `ratio`.
pub fn render_size(output: (u32, u32), ratio: f32) -> (u32, u32) {
    let side = |n: u32| ((n as f32 / ratio.max(1.0)).round() as u32).clamp(1, n.max(1));
    (side(output.0), side(output.1))
}

/// The `index`th jitter of a cycle of `phases`: the Halton (2, 3) sequence
/// from its second point on (the first is the pixel's corner), in pixels
/// about the centre. A cycle as long as the vendors ask: eight times the
/// square of the ratio, and no fewer than `least` (Ray Reconstruction asks
/// for 32 at the least).
pub fn jitter(index: u32, ratio: f32, least: u32) -> [f32; 2] {
    let phases = ((8.0 * ratio * ratio).ceil() as u32).max(least);
    let n = index % phases + 1;
    let halton = |mut i: u32, base: u32| {
        let (mut f, mut r) = (1.0f32, 0.0f32);
        while i > 0 {
            f /= base as f32;
            r += f * (i % base) as f32;
            i /= base;
        }
        r
    };
    [halton(n, 2) - 0.5, halton(n, 3) - 0.5]
}

/// Whether this build has DLSS in it (it is built only where the DLSS SDK
/// is: see build.rs).
pub const DLSS_BUILT: bool = cfg!(all(windows, ngx));

/// Built to be given to others (tools/release.ps1): the libraries are looked
/// for beside the game only, never where this machine has the SDKs.
#[cfg(windows)]
const RELEASED: bool = option_env!("NA_RELEASE").is_some();

static FOLDERS: Mutex<Option<(Vec<PathBuf>, PathBuf)>> = Mutex::new(None);
static NEWS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Where the vendors' libraries are looked for, in order, and a folder
/// NVIDIA's may write its own log to. Before the first frame that asks for
/// either.
pub fn set_folders(libraries: Vec<PathBuf>, data: PathBuf) {
    *FOLDERS.lock().unwrap_or_else(|e| e.into_inner()) = Some((libraries, data));
}

fn folders() -> (Vec<PathBuf>, PathBuf) {
    FOLDERS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| {
        let here = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)).unwrap_or_default();
        (vec![here.clone()], here)
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn tell(line: String) {
    NEWS.lock().unwrap_or_else(|e| e.into_inner()).push(line);
}

/// What has come of the upscalers since last asked: which started, at what
/// sizes, and what failed and why. A line each.
pub fn news() -> Vec<String> {
    std::mem::take(&mut *NEWS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// What an upscaler is given for a frame.
pub(crate) struct Frame<'a> {
    /// The frame at the render size (`HDR_FORMAT`), pre-exposed.
    pub colour: &'a wgpu::Texture,
    /// Its depth, reversed and infinite, in an R32 float target.
    pub depth: &'a wgpu::Texture,
    /// Its motion vectors (Rg16Float): see `motion_px` in frame.wgsl.
    pub motion: &'a wgpu::Texture,
    /// Where the upscaled picture goes: the output's size, `HDR_FORMAT`,
    /// with storage use.
    pub output: &'a wgpu::Texture,
    pub render: (u32, u32),
    pub output_size: (u32, u32),
    /// How far the jitter moved the picture, in pixels, x right, y down.
    pub shift: [f32; 2],
    /// The frames before are no guide to this one.
    pub reset: bool,
    /// Seconds since the frame before.
    pub dt: f32,
    /// For FSR: how far each pixel is to go by this frame rather than the
    /// ones before (R8Unorm, at the render size): see `fs_reactive` in
    /// taa.wgsl.
    pub reactive: Option<&'a wgpu::Texture>,
    /// The camera's near plane (metres) and how tall its view is (radians).
    pub near: f32,
    pub fov_y: f32,
    /// With Ray Reconstruction: what it is told of each surface.
    pub guides: Option<Guides<'a>>,
}

/// What DLSS Ray Reconstruction is told of each pixel's surface besides its
/// colour, at the render size (guides.wgsl).
pub(crate) struct Guides<'a> {
    pub diffuse: &'a wgpu::Texture,
    pub specular: &'a wgpu::Texture,
    /// The normal in the world, and the roughness in alpha.
    pub normals: &'a wgpu::Texture,
    /// How far the ray for what it mirrors went (0: none was sent).
    pub hit: &'a wgpu::Texture,
    /// The camera's view and projection (unjittered), as NGX takes
    /// matrices: row-major, a row vector on the left.
    pub world_to_view: [f32; 16],
    pub view_to_clip: [f32; 16],
}

/// The upscalers of one device.
pub(crate) struct Upscalers {
    #[cfg(windows)]
    inner: platform::Upscalers,
}

impl Upscalers {
    pub fn new() -> Upscalers {
        Upscalers {
            #[cfg(windows)]
            inner: platform::Upscalers::default(),
        }
    }

    /// What `wanted` comes to here (Ray Reconstruction where NVIDIA's can be
    /// had, or else DLSS; DLSS where it can, or else FSR; FSR where AMD's can
    /// be had, or else TAA), and the size to draw a picture of `output` at
    /// for it.
    pub fn resolve(&mut self, device: &wgpu::Device, wanted: Smoothing, output: (u32, u32)) -> (Smoothing, (u32, u32)) {
        #[cfg(windows)]
        {
            self.inner.resolve(device, wanted, output)
        }
        #[cfg(not(windows))]
        {
            let _ = device;
            (if wanted.temporal() { Smoothing::Taa } else { Smoothing::Off }, output)
        }
    }

    /// Upscales `frame` by `which` (as [`Upscalers::resolve`] gave it).
    /// The frame's `parts` so far and what `encoder` holds are submitted
    /// first, and it is a fresh encoder afterwards. False if nothing could
    /// be done (the output is then as it was).
    pub fn run(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, parts: &mut Vec<wgpu::CommandEncoder>, which: Smoothing, frame: &Frame) -> bool {
        #[cfg(windows)]
        {
            self.inner.run(device, queue, encoder, parts, which, frame)
        }
        #[cfg(not(windows))]
        {
            let _ = (device, queue, encoder, parts, which, frame);
            false
        }
    }

    /// Lets go of what the upscalers' own command lists were given, once
    /// the GPU is done with them. Call every frame.
    pub fn tidy(&mut self) {
        #[cfg(windows)]
        self.inner.tidy();
    }
}

#[cfg(windows)]
mod platform {
    use super::{folders, tell, Frame, Scale, Smoothing};
    use wgpu::hal::api::Dx12;
    use windows::core::Interface;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::{
        ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
        D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE,
    };

    /// How many command lists can be in flight.
    const IN_FLIGHT: usize = 3;

    /// A command list of ours on wgpu's queue, recorded anew each time
    /// with one of a few allocators, each reused once the GPU is done with
    /// what it last held.
    struct Lists {
        queue: ID3D12CommandQueue,
        allocators: Vec<ID3D12CommandAllocator>,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        /// The fence value each allocator's last list signals when done.
        done: Vec<u64>,
        signalled: u64,
        next: usize,
        /// What each list read and wrote, held until the GPU is done with
        /// it: wgpu frees a texture once its own last use of it is done, and
        /// knows nothing of these lists, which run after that. Switching away
        /// from DLSS dropped the inputs while its list still read them: the
        /// device was removed (2026-11-05).
        held: Vec<(u64, Vec<wgpu::Texture>)>,
    }

    impl Lists {
        unsafe fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> windows::core::Result<Lists> {
            let allocators = (0..IN_FLIGHT)
                .map(|_| device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT))
                .collect::<windows::core::Result<Vec<_>>>()?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Lists { queue: queue.clone(), allocators, list, fence, done: vec![0; IN_FLIGHT], signalled: 0, next: 0, held: Vec::new() })
        }

        unsafe fn wait(&self, value: u64) {
            if self.fence.GetCompletedValue() < value {
                // With no event, this returns once the fence is there.
                let _ = self.fence.SetEventOnCompletion(value, HANDLE::default());
            }
        }

        /// Records with `f` and executes it on the queue.
        unsafe fn record<R>(&mut self, f: impl FnOnce(&ID3D12GraphicsCommandList) -> R) -> windows::core::Result<R> {
            let at = self.next;
            self.next = (at + 1) % IN_FLIGHT;
            self.wait(self.done[at]);
            self.allocators[at].Reset()?;
            self.list.Reset(&self.allocators[at], None)?;
            let result = f(&self.list);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast::<ID3D12CommandList>()?)]);
            self.signalled += 1;
            self.queue.Signal(&self.fence, self.signalled)?;
            self.done[at] = self.signalled;
            Ok(result)
        }

        /// Waits for everything ever recorded here.
        unsafe fn idle(&self) {
            self.wait(self.signalled);
        }

        /// Holds `textures` until the list last recorded is done.
        fn hold(&mut self, textures: Vec<wgpu::Texture>) {
            self.held.push((self.signalled, textures));
        }

        /// Lets go of what lists the GPU is done with held.
        fn tidy(&mut self) {
            if self.held.is_empty() {
                return;
            }
            let completed = unsafe { self.fence.GetCompletedValue() };
            self.held.retain(|(value, _)| *value > completed);
        }
    }

    fn raw(texture: &wgpu::Texture) -> Option<ID3D12Resource> {
        unsafe { texture.as_hal::<Dx12>().map(|texture| texture.raw_resource().clone()) }
    }

    #[derive(Default)]
    pub(super) struct Upscalers {
        lists: Option<Lists>,
        device: Option<ID3D12Device>,
        #[cfg(ngx)]
        dlss: Option<super::dlss::Dlss>,
        dlss_failed: bool,
        /// Ray Reconstruction given up on (DLSS's own upscaling still had).
        rr_failed: bool,
        fsr: Option<super::fsr::Fsr>,
        fsr_failed: bool,
    }

    impl Drop for Upscalers {
        fn drop(&mut self) {
            if let Some(lists) = &mut self.lists {
                unsafe { lists.idle() };
                lists.held.clear();
            }
        }
    }

    impl Upscalers {
        pub fn tidy(&mut self) {
            if let Some(lists) = &mut self.lists {
                lists.tidy();
            }
        }

        fn device(&mut self, device: &wgpu::Device) -> Option<ID3D12Device> {
            if self.device.is_none() {
                self.device = unsafe { device.as_hal::<Dx12>().map(|hal| hal.raw_device().clone()) };
            }
            self.device.clone()
        }

        fn lists(&mut self, device: &wgpu::Device) -> Option<&mut Lists> {
            if self.lists.is_none() {
                let made = unsafe { device.as_hal::<Dx12>().map(|hal| Lists::new(hal.raw_device(), hal.raw_queue())) };
                match made {
                    Some(Ok(lists)) => self.lists = Some(lists),
                    Some(Err(error)) => {
                        tell(format!("upscaling: no command list of our own on the device ({error})"));
                        return None;
                    }
                    None => return None,
                }
            }
            self.lists.as_mut()
        }

        pub fn resolve(&mut self, device: &wgpu::Device, wanted: Smoothing, output: (u32, u32)) -> (Smoothing, (u32, u32)) {
            let taa = (if wanted.temporal() { Smoothing::Taa } else { Smoothing::Off }, output);
            if !wanted.upscaler() {
                return taa;
            }
            let Some(raw) = self.device(device) else {
                if !self.fsr_failed {
                    tell("upscaling: the device isn't D3D12: TAA instead".into());
                    (self.fsr_failed, self.dlss_failed) = (true, true);
                }
                return taa;
            };
            let scale = wanted.scale();
            if let Smoothing::Dlss(_) | Smoothing::DlssRr(_) = wanted {
                #[cfg(ngx)]
                if !self.dlss_failed {
                    if self.dlss.is_none() {
                        match unsafe { super::dlss::Dlss::start(&raw) } {
                            Ok(dlss) => self.dlss = Some(dlss),
                            Err(why) => {
                                tell(format!("dlss: {why}: FSR instead"));
                                self.dlss_failed = true;
                            }
                        }
                    }
                    if let Some(dlss) = self.dlss.as_ref() {
                        if let (Smoothing::DlssRr(_), false) = (wanted, self.rr_failed) {
                            match dlss.denoising() {
                                Ok(()) => {
                                    if let Some(size) = unsafe { dlss.render_size(output, scale, true) } {
                                        return (wanted, size);
                                    }
                                }
                                Err(why) => {
                                    tell(format!("dlss rr: {why}: DLSS instead"));
                                    self.rr_failed = true;
                                }
                            }
                        }
                        if let Some(size) = unsafe { dlss.render_size(output, scale, false) } {
                            return (Smoothing::Dlss(scale), size);
                        }
                    }
                }
                #[cfg(not(ngx))]
                if !self.dlss_failed {
                    tell("dlss: this build has no DLSS (the DLSS SDK wasn't there to build with): FSR instead".into());
                    self.dlss_failed = true;
                }
            }
            if !self.fsr_failed && self.fsr.is_none() {
                match unsafe { super::fsr::Fsr::load() } {
                    Ok(fsr) => self.fsr = Some(fsr),
                    Err(why) => {
                        tell(format!("fsr: {why}: TAA instead"));
                        self.fsr_failed = true;
                    }
                }
            }
            match &self.fsr {
                Some(_) => {
                    let _ = raw;
                    (Smoothing::Fsr(scale), super::render_size(output, scale.ratio()))
                }
                None => taa,
            }
        }

        pub fn run(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, parts: &mut Vec<wgpu::CommandEncoder>, which: Smoothing, frame: &Frame) -> bool {
            let (Some(colour), Some(depth), Some(motion), Some(output)) = (raw(frame.colour), raw(frame.depth), raw(frame.motion), raw(frame.output)) else {
                return false;
            };
            let Some(device12) = self.device(device) else { return false };
            if self.lists(device).is_none() {
                return false;
            }
            let reactive = match frame.reactive.filter(|_| matches!(which, Smoothing::Fsr(_))) {
                Some(texture) => match raw(texture) {
                    Some(resource) => Some(resource),
                    None => return false,
                },
                None => None,
            };
            // The inputs to be read, the output to be written: the states
            // the libraries are told they are in. Then what was recorded so
            // far goes to the queue ahead of the libraries' own work.
            use wgpu::{TextureTransition, TextureUses};
            let read = |texture| TextureTransition { texture, selector: None, state: TextureUses::RESOURCE };
            let write = TextureTransition { texture: frame.output, selector: None, state: TextureUses::STORAGE_READ_WRITE };
            let mut transitions = vec![read(frame.colour), read(frame.depth), read(frame.motion), write];
            if let (Some(texture), Some(_)) = (frame.reactive, &reactive) {
                transitions.push(read(texture));
            }
            let mut guides = None;
            if let Some(g) = &frame.guides {
                transitions.extend([read(g.diffuse), read(g.specular), read(g.normals), read(g.hit)]);
                let (Some(diffuse), Some(specular), Some(normals), Some(hit)) = (raw(g.diffuse), raw(g.specular), raw(g.normals), raw(g.hit)) else {
                    return false;
                };
                guides = Some(GuideResources { diffuse, specular, normals, hit });
            }
            encoder.transition_resources(std::iter::empty(), transitions.into_iter());
            let before = std::mem::replace(encoder, device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("after-upscaling") }));
            crate::gpu::at("finishing the commands before the upscaler");
            let before = before.finish();
            crate::gpu::at("submitting the commands before the upscaler");
            queue.submit(std::mem::take(parts).into_iter().map(wgpu::CommandEncoder::finish).chain([before]));
            crate::gpu::at("the upscaler's own work");
            let resources = Resources { colour, depth, motion, output, reactive, guides };
            let done = self.record(which, frame, &resources, &device12);
            if let Some(lists) = self.lists.as_mut() {
                let mut textures = vec![frame.colour.clone(), frame.depth.clone(), frame.motion.clone(), frame.output.clone()];
                textures.extend(frame.reactive.cloned());
                if let Some(g) = &frame.guides {
                    textures.extend([g.diffuse.clone(), g.specular.clone(), g.normals.clone(), g.hit.clone()]);
                }
                lists.hold(textures);
            }
            done
        }

        fn record(&mut self, which: Smoothing, frame: &Frame, resources: &Resources, device12: &ID3D12Device) -> bool {
            let Some(lists) = self.lists.as_mut() else { return false };
            let done = match which {
                #[cfg(ngx)]
                Smoothing::Dlss(scale) | Smoothing::DlssRr(scale) => match self.dlss.as_mut() {
                    Some(dlss) => {
                        // Its feature is made for the sizes; made again (the
                        // GPU done with the old one first) when they change.
                        let denoising = matches!(which, Smoothing::DlssRr(_));
                        if dlss.stale(scale, denoising, frame) {
                            unsafe { lists.idle() };
                        }
                        unsafe { lists.record(|list| dlss.evaluate(list, scale, denoising, frame, resources)) }
                    }
                    None => return false,
                },
                Smoothing::Fsr(scale) => match self.fsr.as_mut() {
                    Some(fsr) => {
                        // Likewise its context.
                        if fsr.stale(scale, frame) {
                            unsafe { lists.idle() };
                        }
                        unsafe { lists.record(|list| fsr.dispatch(device12, list, scale, frame, resources)) }
                    }
                    None => return false,
                },
                _ => return false,
            };
            let why = match done {
                Ok(Ok(())) => return true,
                Ok(Err(why)) => why,
                Err(error) => format!("upscaling: the command list failed ({error})"),
            };
            // Given up on for the session, once the GPU is done with it:
            // DLSS falls back to FSR, FSR to TAA (`resolve`).
            unsafe { lists.idle() };
            match which {
                Smoothing::DlssRr(_) => {
                    tell(format!("{why}: DLSS instead"));
                    self.rr_failed = true;
                }
                Smoothing::Dlss(_) => {
                    tell(format!("{why}: FSR instead"));
                    #[cfg(ngx)]
                    {
                        self.dlss = None;
                    }
                    self.dlss_failed = true;
                }
                _ => {
                    tell(format!("{why}: TAA instead"));
                    self.fsr = None;
                    self.fsr_failed = true;
                }
            }
            false
        }
    }

    /// The D3D12 resources of a [`Frame`].
    pub(super) struct Resources {
        pub colour: ID3D12Resource,
        pub depth: ID3D12Resource,
        pub motion: ID3D12Resource,
        pub output: ID3D12Resource,
        pub reactive: Option<ID3D12Resource>,
        pub guides: Option<GuideResources>,
    }

    /// The D3D12 resources of a frame's [`super::Guides`].
    #[cfg_attr(not(ngx), allow(dead_code))]
    pub(super) struct GuideResources {
        pub diffuse: ID3D12Resource,
        pub specular: ID3D12Resource,
        pub normals: ID3D12Resource,
        pub hit: ID3D12Resource,
    }

    #[allow(dead_code)]
    pub(super) fn scale_name(scale: Scale) -> &'static str {
        scale.name()
    }

    pub(super) fn libraries() -> Vec<std::path::PathBuf> {
        folders().0
    }

    /// The name of the card `device` is on, as DXGI has it ("NVIDIA GeForce
    /// RTX 3070").
    #[cfg_attr(not(ngx), allow(dead_code))]
    pub(super) fn card_name(device: &ID3D12Device) -> Option<String> {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).ok()?;
            let description = adapter.GetDesc1().ok()?.Description;
            let len = description.iter().position(|&c| c == 0).unwrap_or(description.len());
            Some(String::from_utf16_lossy(&description[..len]))
        }
    }

    pub(super) fn data_folder() -> std::path::PathBuf {
        folders().1
    }
}

/// NVIDIA's DLSS by NGX's D3D12 calls.
#[cfg(all(windows, ngx))]
mod dlss {
    use super::platform::{data_folder, libraries, GuideResources, Resources};
    use super::{tell, Frame, Scale};
    use std::ffi::{c_char, c_void, CString};
    use std::os::windows::ffi::OsStrExt;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};

    #[repr(C)]
    struct PathListInfo {
        path: *const *const u16,
        length: u32,
    }

    #[repr(C)]
    struct LoggingInfo {
        callback: *const c_void,
        minimum: i32,
        disable_other_sinks: bool,
    }

    #[repr(C)]
    struct FeatureCommonInfo {
        paths: PathListInfo,
        internal: *mut c_void,
        logging: LoggingInfo,
    }

    /// `NVSDK_NGX_VERSION_API_MACRO` of the SDK this was written against.
    const API_VERSION: i32 = 0x15;
    /// `NVSDK_NGX_ENGINE_TYPE_CUSTOM`.
    const ENGINE_CUSTOM: i32 = 0;
    /// What NGX knows this program by: any GUID of our own.
    const PROJECT: &str = "6e1f0a52-7c1d-4b8e-9a35-2f4d0c9be7a1";
    /// `NVSDK_NGX_Feature_SuperSampling`.
    const SUPER_SAMPLING: i32 = 1;
    /// `NVSDK_NGX_Feature_RayReconstruction`.
    const RAY_RECONSTRUCTION: i32 = 13;
    /// `NVSDK_NGX_DLSS_Feature_Flags_`: IsHDR, MVLowRes, DepthInverted.
    const FLAGS: i32 = 1 | 2 | 8;
    /// `NVSDK_NGX_DLSS_Feature_Flags_AutoExposure`: DLSS finds the exposure
    /// itself. The picture it is given isn't at the brightness it is shown
    /// at (the bridge's gain comes after, and the game's own tone curve), and
    /// an exposure of 1 told it so wrongly that it ghosted and blurred.
    const AUTO_EXPOSURE: i32 = 1 << 6;
    /// `NVSDK_NGX_DLSS_Hint_Render_Preset_K`: the first transformer model.
    const PRESET_K: u32 = 11;

    extern "C" {
        fn NVSDK_NGX_D3D12_Init_with_ProjectID(
            project: *const c_char,
            engine: i32,
            engine_version: *const c_char,
            data_path: *const u16,
            device: *mut c_void,
            info: *const FeatureCommonInfo,
            version: i32,
        ) -> u32;
        fn NVSDK_NGX_D3D12_Shutdown1(device: *mut c_void) -> u32;
        fn NVSDK_NGX_D3D12_GetCapabilityParameters(parameters: *mut *mut c_void) -> u32;
        fn NVSDK_NGX_D3D12_DestroyParameters(parameters: *mut c_void) -> u32;
        fn NVSDK_NGX_D3D12_CreateFeature(list: *mut c_void, feature: i32, parameters: *mut c_void, handle: *mut *mut c_void) -> u32;
        fn NVSDK_NGX_D3D12_ReleaseFeature(handle: *mut c_void) -> u32;
        fn NVSDK_NGX_D3D12_EvaluateFeature_C(list: *mut c_void, handle: *const c_void, parameters: *const c_void, callback: *const c_void) -> u32;
        fn NVSDK_NGX_Parameter_GetI(parameters: *mut c_void, name: *const c_char, value: *mut i32) -> u32;
        fn NVSDK_NGX_Parameter_GetUI(parameters: *mut c_void, name: *const c_char, value: *mut u32) -> u32;
        fn NVSDK_NGX_Parameter_GetVoidPointer(parameters: *mut c_void, name: *const c_char, value: *mut *mut c_void) -> u32;
        fn NVSDK_NGX_Parameter_SetUI(parameters: *mut c_void, name: *const c_char, value: u32);
        fn NVSDK_NGX_Parameter_SetI(parameters: *mut c_void, name: *const c_char, value: i32);
        fn NVSDK_NGX_Parameter_SetF(parameters: *mut c_void, name: *const c_char, value: f32);
        fn NVSDK_NGX_Parameter_SetD3d12Resource(parameters: *mut c_void, name: *const c_char, value: *mut c_void);
        fn NVSDK_NGX_Parameter_SetVoidPointer(parameters: *mut c_void, name: *const c_char, value: *mut c_void);
    }

    /// `NVSDK_NGX_SUCCEED`.
    fn ok(result: u32) -> bool {
        result & 0xfff0_0000 != 0xbad0_0000
    }

    fn name(name: &str) -> CString {
        CString::new(name).expect("no nul in a name")
    }

    unsafe fn int(parameters: *mut c_void, key: &str) -> Option<i32> {
        let mut value = 0;
        ok(NVSDK_NGX_Parameter_GetI(parameters, name(key).as_ptr(), &mut value)).then_some(value)
    }

    unsafe fn unsigned(parameters: *mut c_void, key: &str) -> Option<u32> {
        let mut value = 0;
        ok(NVSDK_NGX_Parameter_GetUI(parameters, name(key).as_ptr(), &mut value)).then_some(value)
    }

    unsafe fn set_ui(parameters: *mut c_void, key: &str, value: u32) {
        NVSDK_NGX_Parameter_SetUI(parameters, name(key).as_ptr(), value);
    }

    unsafe fn set_i(parameters: *mut c_void, key: &str, value: i32) {
        NVSDK_NGX_Parameter_SetI(parameters, name(key).as_ptr(), value);
    }

    unsafe fn set_f(parameters: *mut c_void, key: &str, value: f32) {
        NVSDK_NGX_Parameter_SetF(parameters, name(key).as_ptr(), value);
    }

    unsafe fn set_resource(parameters: *mut c_void, key: &str, value: *mut c_void) {
        NVSDK_NGX_Parameter_SetD3d12Resource(parameters, name(key).as_ptr(), value);
    }

    fn wide(path: &std::path::Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// The feature as made: for which sizes and quality, and whether it is
    /// Ray Reconstruction's.
    struct Feature {
        handle: *mut c_void,
        key: ((u32, u32), (u32, u32), i32, bool),
    }

    pub(super) struct Dlss {
        device: ID3D12Device,
        parameters: *mut c_void,
        feature: Option<Feature>,
        /// The sizes asked for (and whether for Ray Reconstruction), and
        /// NGX's answer.
        sizes: std::cell::RefCell<Vec<((u32, u32), i32, bool, Option<(u32, u32)>)>>,
        /// Whether Ray Reconstruction can be had, or why not.
        denoising: Result<(), String>,
        /// Whether the card is older than the RTX 40s, where NVIDIA's own
        /// numbers have the newer models (L for ultra performance, M for
        /// performance, the defaults) at two to three times K's cost: on a
        /// 3070 at 1440p, 4.0 and 3.0 ms against 1.5.
        older_card: bool,
    }

    // NGX's handles are used from one thread at a time: the renderer's,
    // which may be made on another and moved.
    unsafe impl Send for Dlss {}

    impl Dlss {
        /// Starts NGX on `device` and asks whether DLSS can be had there.
        pub unsafe fn start(device: &ID3D12Device) -> Result<Dlss, String> {
            let mut folders: Vec<std::path::PathBuf> = libraries();
            if let Some(sdk) = option_env!("DLSS_SDK").filter(|_| !super::RELEASED) {
                folders.push(std::path::Path::new(sdk).join("lib").join("Windows_x86_64").join("rel"));
            }
            let folders: Vec<Vec<u16>> = folders.iter().map(|folder| wide(folder)).collect();
            let pointers: Vec<*const u16> = folders.iter().map(|folder| folder.as_ptr()).collect();
            let info = FeatureCommonInfo {
                paths: PathListInfo { path: pointers.as_ptr(), length: pointers.len() as u32 },
                internal: std::ptr::null_mut(),
                logging: LoggingInfo { callback: std::ptr::null(), minimum: 0, disable_other_sinks: false },
            };
            let (project, version, data) = (name(PROJECT), name("1.0"), wide(&data_folder()));
            let started = NVSDK_NGX_D3D12_Init_with_ProjectID(project.as_ptr(), ENGINE_CUSTOM, version.as_ptr(), data.as_ptr(), device.as_raw(), &info, API_VERSION);
            if !ok(started) {
                return Err(format!("NGX didn't start (result {started:#x}): no NVIDIA card or driver for it"));
            }
            let mut parameters: *mut c_void = std::ptr::null_mut();
            let asked = NVSDK_NGX_D3D12_GetCapabilityParameters(&mut parameters);
            if !ok(asked) || parameters.is_null() {
                NVSDK_NGX_D3D12_Shutdown1(device.as_raw());
                return Err(format!("NGX wouldn't say what it can do (result {asked:#x})"));
            }
            let available = int(parameters, "SuperSampling.Available");
            if available != Some(1) {
                let driver = int(parameters, "SuperSampling.NeedsUpdatedDriver");
                let result = int(parameters, "SuperSampling.FeatureInitResult").map(|r| r as u32);
                NVSDK_NGX_D3D12_DestroyParameters(parameters);
                NVSDK_NGX_D3D12_Shutdown1(device.as_raw());
                return Err(format!(
                    "not available here (needs a newer driver: {driver:?}; its own result: {result:#x?}; is nvngx_dlss.dll beside the game?)"
                ));
            }
            tell("dlss: NGX started on wgpu's D3D12 device".into());
            let denoising = match int(parameters, "SuperSamplingDenoising.Available") {
                Some(1) => Ok(()),
                _ => {
                    let driver = int(parameters, "SuperSamplingDenoising.NeedsUpdatedDriver");
                    let result = int(parameters, "SuperSamplingDenoising.FeatureInitResult").map(|r| r as u32);
                    Err(format!("not available here (needs a newer driver: {driver:?}; its own result: {result:#x?}; is nvngx_dlssd.dll beside the game?)"))
                }
            };
            // What a feature let go of is let go of at once, not kept for the
            // next (a change of mode would otherwise hold both).
            set_i(parameters, "FreeMemOnReleaseFeature", 1);
            let card = super::platform::card_name(device).unwrap_or_default();
            let older_card = !["RTX 40", "RTX 50", "RTX 60", "Ada", "Blackwell"].iter().any(|newer| card.contains(newer));
            if older_card {
                tell(format!("dlss: {card}: preset K at every scale (the newer models cost two to three times as much here)"));
            }
            Ok(Dlss { device: device.clone(), parameters, feature: None, sizes: Default::default(), denoising, older_card })
        }

        /// Whether Ray Reconstruction can be had here, or why not.
        pub fn denoising(&self) -> Result<(), String> {
            self.denoising.clone()
        }

        /// The size DLSS (`denoising`: Ray Reconstruction) draws a picture
        /// of `output` at for `scale`, as `NGX_DLSS_GET_OPTIMAL_SETTINGS`
        /// (`NGX_DLSSD_GET_OPTIMAL_SETTINGS`) asks it (once for each).
        pub unsafe fn render_size(&self, output: (u32, u32), scale: Scale, denoising: bool) -> Option<(u32, u32)> {
            let quality = scale.ngx();
            if let Some((_, _, _, size)) = self.sizes.borrow().iter().find(|(o, q, d, _)| *o == output && *q == quality && *d == denoising) {
                return *size;
            }
            let size = self.optimal(output, quality, denoising);
            let which = if denoising { "dlss rr" } else { "dlss" };
            match size {
                Some((w, h)) => tell(format!("{which}: {}: {}x{} drawn at {w}x{h}", super::platform::scale_name(scale), output.0, output.1)),
                None => tell(format!("{which}: {}: NGX gave no size for {}x{}", super::platform::scale_name(scale), output.0, output.1)),
            }
            self.sizes.borrow_mut().push((output, quality, denoising, size));
            size
        }

        unsafe fn optimal(&self, output: (u32, u32), quality: i32, denoising: bool) -> Option<(u32, u32)> {
            if quality == Scale::Native.ngx() {
                return Some(output);
            }
            let p = self.parameters;
            let mut callback: *mut c_void = std::ptr::null_mut();
            let asked = if denoising { "DLSSDOptimalSettingsCallback" } else { "DLSSOptimalSettingsCallback" };
            NVSDK_NGX_Parameter_GetVoidPointer(p, name(asked).as_ptr(), &mut callback);
            if callback.is_null() {
                return None;
            }
            set_ui(p, "Width", output.0);
            set_ui(p, "Height", output.1);
            set_i(p, "PerfQualityValue", quality);
            set_i(p, "RTXValue", 0);
            let ask: unsafe extern "C" fn(*mut c_void) -> u32 = std::mem::transmute(callback);
            if !ok(ask(p)) {
                return None;
            }
            Some((unsigned(p, "OutWidth")?, unsigned(p, "OutHeight")?)).filter(|(w, h)| *w > 0 && *h > 0 && *w <= output.0 && *h <= output.1)
        }

        /// Whether the feature there is is for other sizes or another
        /// quality than `frame`'s: the GPU must be done with it before it
        /// is made over.
        pub fn stale(&self, scale: Scale, denoising: bool, frame: &Frame) -> bool {
            self.feature.as_ref().is_some_and(|feature| feature.key != (frame.render, frame.output_size, scale.ngx(), denoising))
        }

        /// Records DLSS's work on `frame` into `list` (`denoising`: Ray
        /// Reconstruction's, with the frame's guides), making the feature
        /// first (again, if the sizes, quality or kind changed: see `stale`).
        pub unsafe fn evaluate(&mut self, list: &ID3D12GraphicsCommandList, scale: Scale, denoising: bool, frame: &Frame, r: &Resources) -> Result<(), String> {
            let p = self.parameters;
            let key = (frame.render, frame.output_size, scale.ngx(), denoising);
            let guides = match (denoising, &frame.guides, &r.guides) {
                (false, ..) => None,
                (true, Some(g), Some(resources)) => Some((g, resources)),
                _ => return Err("dlss rr: the frame came without its guides".into()),
            };
            let which = if denoising { "dlss rr" } else { "dlss" };
            if self.stale(scale, denoising, frame) {
                if let Some(feature) = self.feature.take() {
                    NVSDK_NGX_D3D12_ReleaseFeature(feature.handle);
                }
            }
            let mut reset = frame.reset;
            if self.feature.is_none() {
                set_ui(p, "CreationNodeMask", 1);
                set_ui(p, "VisibilityNodeMask", 1);
                set_ui(p, "Width", frame.render.0);
                set_ui(p, "Height", frame.render.1);
                set_ui(p, "OutWidth", frame.output_size.0);
                set_ui(p, "OutHeight", frame.output_size.1);
                set_i(p, "PerfQualityValue", scale.ngx());
                set_i(p, "DLSS.Feature.Create.Flags", if denoising { FLAGS } else { FLAGS | AUTO_EXPOSURE });
                let preset = if self.older_card { PRESET_K } else { 0 };
                for mode in ["DLAA", "Quality", "Balanced", "Performance", "UltraPerformance", "UltraQuality"] {
                    set_ui(p, &format!("DLSS.Hint.Render.Preset.{mode}"), preset);
                }
                set_i(p, "DLSS.Enable.Output.Subrects", 0);
                // Ray Reconstruction's own: its one denoiser, the roughness
                // in the normals' alpha, the depth buffer's own depth.
                set_i(p, "DLSS.Denoise.Mode", denoising as i32);
                set_i(p, "DLSS.Roughness.Mode", 1);
                set_i(p, "DLSS.Use.HW.Depth", 1);
                let mut handle: *mut c_void = std::ptr::null_mut();
                let made = NVSDK_NGX_D3D12_CreateFeature(list.as_raw(), if denoising { RAY_RECONSTRUCTION } else { SUPER_SAMPLING }, p, &mut handle);
                if !ok(made) || handle.is_null() {
                    return Err(format!("{which}: the feature wasn't made for {}x{} to {}x{} (result {made:#x})", key.0 .0, key.0 .1, key.1 .0, key.1 .1));
                }
                tell(format!("{which}: {} from {}x{} to {}x{}", super::platform::scale_name(scale), key.0 .0, key.0 .1, key.1 .0, key.1 .1));
                self.feature = Some(Feature { handle, key });
                reset = true;
            }
            let handle = self.feature.as_ref().map(|feature| feature.handle).unwrap_or(std::ptr::null_mut());
            set_resource(p, "Color", r.colour.as_raw());
            set_resource(p, "Output", r.output.as_raw());
            set_resource(p, "Depth", r.depth.as_raw());
            set_resource(p, "MotionVectors", r.motion.as_raw());
            // (Its own exposure, and Ray Reconstruction takes none.)
            set_resource(p, "ExposureTexture", std::ptr::null_mut());
            set_resource(p, "TransparencyMask", std::ptr::null_mut());
            set_resource(p, "DLSS.Input.Bias.Current.Color.Mask", std::ptr::null_mut());
            set_f(p, "Jitter.Offset.X", frame.shift[0]);
            set_f(p, "Jitter.Offset.Y", frame.shift[1]);
            set_f(p, "Sharpness", 0.0);
            set_i(p, "Reset", reset as i32);
            set_f(p, "MV.Scale.X", 1.0);
            set_f(p, "MV.Scale.Y", 1.0);
            set_ui(p, "DLSS.Render.Subrect.Dimensions.Width", frame.render.0);
            set_ui(p, "DLSS.Render.Subrect.Dimensions.Height", frame.render.1);
            set_f(p, "DLSS.Pre.Exposure", 1.0);
            set_f(p, "DLSS.Exposure.Scale", 1.0);
            set_f(p, "FrameTimeDeltaInMsec", frame.dt * 1000.0);
            // Ray Reconstruction's guides (none to DLSS's own, which would
            // find the last ones in the parameters otherwise). The matrices
            // are read during the call.
            let (mut world_to_view, mut view_to_clip) = guides.map_or(([0.0f32; 16], [0.0f32; 16]), |(g, _)| (g.world_to_view, g.view_to_clip));
            let resource = |which: fn(&GuideResources) -> &windows::Win32::Graphics::Direct3D12::ID3D12Resource| guides.map_or(std::ptr::null_mut(), |(_, r)| which(r).as_raw());
            set_resource(p, "DLSS.Input.DiffuseAlbedo", resource(|r| &r.diffuse));
            set_resource(p, "DLSS.Input.SpecularAlbedo", resource(|r| &r.specular));
            set_resource(p, "GBuffer.Normals", resource(|r| &r.normals));
            set_resource(p, "GBuffer.Roughness", resource(|r| &r.normals));
            set_resource(p, "DLSSD.SpecularHitDistance", resource(|r| &r.hit));
            let matrix = |m: &mut [f32; 16]| if guides.is_some() { m.as_mut_ptr().cast::<c_void>() } else { std::ptr::null_mut() };
            NVSDK_NGX_Parameter_SetVoidPointer(p, name("WorldToViewMatrix").as_ptr(), matrix(&mut world_to_view));
            NVSDK_NGX_Parameter_SetVoidPointer(p, name("ViewToClipMatrix").as_ptr(), matrix(&mut view_to_clip));
            let done = NVSDK_NGX_D3D12_EvaluateFeature_C(list.as_raw(), handle, p, std::ptr::null());
            if !ok(done) {
                return Err(format!("{which}: evaluating failed (result {done:#x})"));
            }
            Ok(())
        }
    }

    impl Drop for Dlss {
        fn drop(&mut self) {
            unsafe {
                if let Some(feature) = self.feature.take() {
                    NVSDK_NGX_D3D12_ReleaseFeature(feature.handle);
                }
                NVSDK_NGX_D3D12_DestroyParameters(self.parameters);
                NVSDK_NGX_D3D12_Shutdown1(self.device.as_raw());
            }
        }
    }
}

/// AMD's FSR 3.1, by the FidelityFX SDK's own API (`ffx_api.h`,
/// `ffx_upscale.h`, `dx12/ffx_api_dx12.h`), from its loader DLL.
#[cfg(windows)]
mod fsr {
    use super::platform::{libraries, Resources};
    use super::{tell, Frame, Scale};
    use std::ffi::{c_char, c_void};
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

    /// `ffxApiHeader`.
    #[repr(C)]
    struct Header {
        kind: u64,
        next: *mut Header,
    }

    /// `FfxApiResourceDescription`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Description {
        kind: u32,
        format: u32,
        width: u32,
        height: u32,
        depth: u32,
        mip_count: u32,
        flags: u32,
        usage: u32,
    }

    /// `FfxApiResource`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Resource {
        resource: *mut c_void,
        description: Description,
        state: u32,
    }

    const NONE: Resource = Resource { resource: std::ptr::null_mut(), description: Description { kind: 0, format: 0, width: 0, height: 0, depth: 0, mip_count: 0, flags: 0, usage: 0 }, state: 0 };

    /// `ffxCreateContextDescUpscale`.
    #[repr(C)]
    struct CreateUpscale {
        header: Header,
        flags: u32,
        max_render: [u32; 2],
        max_upscale: [u32; 2],
        message: Option<unsafe extern "C" fn(u32, *const u16)>,
    }

    /// `ffxCreateBackendDX12Desc`.
    #[repr(C)]
    struct BackendDx12 {
        header: Header,
        device: *mut c_void,
    }

    /// `ffxCreateContextDescUpscaleVersion`.
    #[repr(C)]
    struct UpscaleVersion {
        header: Header,
        version: u32,
    }

    /// `ffxDispatchDescUpscale`.
    #[repr(C)]
    struct DispatchUpscale {
        header: Header,
        command_list: *mut c_void,
        colour: Resource,
        depth: Resource,
        motion_vectors: Resource,
        exposure: Resource,
        reactive: Resource,
        transparency_and_composition: Resource,
        output: Resource,
        jitter_offset: [f32; 2],
        motion_vector_scale: [f32; 2],
        render_size: [u32; 2],
        upscale_size: [u32; 2],
        enable_sharpening: bool,
        sharpness: f32,
        frame_time_delta: f32,
        pre_exposure: f32,
        reset: bool,
        camera_near: f32,
        camera_far: f32,
        camera_fov_angle_vertical: f32,
        view_space_to_meters_factor: f32,
        flags: u32,
    }

    /// `ffxQueryGetProviderVersion`.
    #[repr(C)]
    struct ProviderVersion {
        header: Header,
        version_id: u64,
        version_name: *const c_char,
    }

    // `FFX_API_MAKE_EFFECT_SUB_ID(FFX_API_EFFECT_ID_UPSCALE, ...)` and the
    // DX12 backend's id.
    const CREATE_UPSCALE: u64 = 0x0001_0000;
    const DISPATCH_UPSCALE: u64 = 0x0001_0001;
    const CREATE_UPSCALE_VERSION: u64 = 0x0001_000b;
    const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
    const QUERY_PROVIDER_VERSION: u64 = 6;
    /// `FFX_UPSCALER_VERSION` of the headers this was written against (4.1.1).
    const UPSCALER_VERSION: u32 = (4 << 22) | (1 << 12) | 1;
    /// `FfxApiCreateContextUpscaleFlags`: high dynamic range, depth
    /// inverted, depth infinite, its own exposure (as DLSS: see
    /// `AUTO_EXPOSURE` there).
    const FLAGS: u32 = 1 | (1 << 3) | (1 << 4) | (1 << 5);
    /// `FfxApiSurfaceFormat`s and `FfxApiResourceState`s, as used here.
    const RGBA16_FLOAT: u32 = 4;
    const RG16_FLOAT: u32 = 18;
    const R32_FLOAT: u32 = 28;
    const R8_UNORM: u32 = 25;
    const TEXTURE_2D: u32 = 2;
    const USAGE_UAV: u32 = 2;
    const READ: u32 = (1 << 2) | (1 << 3);
    const UNORDERED_ACCESS: u32 = 1 << 1;
    /// How much FSR's own sharpening (RCAS) sharpens, 0 to 1.
    const SHARPNESS: f32 = 0.4;
    /// `ffxConfigureDescUpscaleKeyValue`.
    #[repr(C)]
    struct KeyValue {
        header: Header,
        key: u64,
        u64: u64,
        ptr: *mut c_void,
    }
    const CONFIGURE_KEY_VALUE: u64 = 0x0001_0007;
    /// `FfxApiConfigureUpscaleKey`s and what they are set to, after AMD's
    /// notes in `ffx_upscale.h`: what is uncovered (or the reactive mask
    /// names) starts adding up at once, which keeps thin blades crossing
    /// each other from flashing; and a little slower than by default, the
    /// mask taking over where things move of themselves.
    const TUNING: [(u64, f32); 2] = [
        // fAccumulationAddedPerFrame (0.333).
        (3, 0.25),
        // fMinDisocclusionAccumulation (-0.333).
        (4, 0.0),
    ];

    type CreateContext = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
    type DestroyContext = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
    type Query = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;
    type Dispatch = unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32;
    type Configure = unsafe extern "C" fn(*mut *mut c_void, *const Header) -> u32;

    unsafe extern "C" fn message(kind: u32, text: *const u16) {
        if text.is_null() {
            return;
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        tell(format!("fsr says ({}): {}", if kind == 0 { "error" } else { "warning" }, text.trim()));
    }

    struct Context {
        context: *mut c_void,
        key: ((u32, u32), (u32, u32)),
    }

    pub(super) struct Fsr {
        _module: HMODULE,
        create: CreateContext,
        destroy: DestroyContext,
        query: Query,
        dispatch: Dispatch,
        /// (Not in every loader: tuning is left out without it.)
        configure: Option<Configure>,
        context: Option<Context>,
    }

    // As NGX's (see `Dlss`).
    unsafe impl Send for Fsr {}

    impl Fsr {
        /// Loads AMD's loader DLL from the first of the folders that has it.
        pub unsafe fn load() -> Result<Fsr, String> {
            let mut folders = libraries();
            if let Some(sdk) = option_env!("FFX_SDK").filter(|_| !super::RELEASED) {
                folders.push(std::path::Path::new(sdk).join("signedbin"));
            }
            let path = folders
                .iter()
                .map(|folder| folder.join("amd_fidelityfx_loader_dx12.dll"))
                .find(|path| path.exists() && path.with_file_name("amd_fidelityfx_upscaler_dx12.dll").exists())
                .ok_or("amd_fidelityfx_loader_dx12.dll and amd_fidelityfx_upscaler_dx12.dll aren't beside the game")?;
            let wide: Vec<u16> = path.as_os_str().encode_wide_nul();
            // Its own folder is searched for what it loads in turn.
            let module = LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_WITH_ALTERED_SEARCH_PATH).map_err(|error| format!("{} didn't load ({error})", path.display()))?;
            let find = |name: &[u8]| GetProcAddress(module, windows::core::PCSTR(name.as_ptr())).ok_or_else(|| format!("{} has no {}", path.display(), String::from_utf8_lossy(&name[..name.len() - 1])));
            Ok(Fsr {
                _module: module,
                create: std::mem::transmute(find(b"ffxCreateContext\0")?),
                destroy: std::mem::transmute(find(b"ffxDestroyContext\0")?),
                query: std::mem::transmute(find(b"ffxQuery\0")?),
                dispatch: std::mem::transmute(find(b"ffxDispatch\0")?),
                configure: find(b"ffxConfigure\0").ok().map(|f| std::mem::transmute::<_, Configure>(f)),
                context: None,
            })
        }

        /// Whether the context there is is for other sizes than `frame`'s:
        /// the GPU must be done with it before it is made over.
        pub fn stale(&self, _scale: Scale, frame: &Frame) -> bool {
            self.context.as_ref().is_some_and(|context| context.key != (frame.render, frame.output_size))
        }

        unsafe fn make(&mut self, device: &ID3D12Device, frame: &Frame) -> Result<(), String> {
            let key = (frame.render, frame.output_size);
            if self.context.as_ref().is_some_and(|context| context.key == key) {
                return Ok(());
            }
            if let Some(mut old) = self.context.take() {
                (self.destroy)(&mut old.context, std::ptr::null());
            }
            let mut version = UpscaleVersion { header: Header { kind: CREATE_UPSCALE_VERSION, next: std::ptr::null_mut() }, version: UPSCALER_VERSION };
            let mut backend = BackendDx12 { header: Header { kind: CREATE_BACKEND_DX12, next: &mut version.header }, device: device.as_raw() };
            let mut create = CreateUpscale {
                header: Header { kind: CREATE_UPSCALE, next: &mut backend.header },
                flags: FLAGS,
                max_render: [frame.render.0, frame.render.1],
                max_upscale: [frame.output_size.0, frame.output_size.1],
                message: Some(message),
            };
            let mut context: *mut c_void = std::ptr::null_mut();
            let made = (self.create)(&mut context, &mut create.header, std::ptr::null());
            if made != 0 || context.is_null() {
                return Err(format!("fsr: no context for {}x{} to {}x{} (result {made})", key.0 .0, key.0 .1, key.1 .0, key.1 .1));
            }
            let mut provider = ProviderVersion { header: Header { kind: QUERY_PROVIDER_VERSION, next: std::ptr::null_mut() }, version_id: 0, version_name: std::ptr::null() };
            let named = (self.query)(&mut context, &mut provider.header) == 0 && !provider.version_name.is_null();
            let version = if named { std::ffi::CStr::from_ptr(provider.version_name).to_string_lossy().into_owned() } else { "unknown".into() };
            tell(format!("fsr: {version}, from {}x{} to {}x{}", key.0 .0, key.0 .1, key.1 .0, key.1 .1));
            if let Some(configure) = self.configure {
                for (key, mut value) in TUNING {
                    // (The value is read through the pointer, during the call.)
                    let setting = KeyValue { header: Header { kind: CONFIGURE_KEY_VALUE, next: std::ptr::null_mut() }, key, u64: 0, ptr: (&mut value as *mut f32).cast() };
                    let done = configure(&mut context, &setting.header);
                    if done != 0 {
                        tell(format!("fsr: setting {key} to {value} failed (result {done})"));
                    }
                }
            }
            self.context = Some(Context { context, key });
            Ok(())
        }

        /// Records FSR's work on `frame` into `list`.
        pub unsafe fn dispatch(&mut self, device: &ID3D12Device, list: &ID3D12GraphicsCommandList, _scale: Scale, frame: &Frame, r: &Resources) -> Result<(), String> {
            let fresh = self.context.as_ref().is_none_or(|context| context.key != (frame.render, frame.output_size));
            self.make(device, frame)?;
            let Some(context) = self.context.as_mut() else { return Err("fsr: no context".into()) };
            let texture = |resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource, format: u32, (width, height): (u32, u32), usage: u32, state: u32| Resource {
                resource: resource.as_raw(),
                description: Description { kind: TEXTURE_2D, format, width, height, depth: 1, mip_count: 1, flags: 0, usage },
                state,
            };
            let dispatch = DispatchUpscale {
                header: Header { kind: DISPATCH_UPSCALE, next: std::ptr::null_mut() },
                command_list: list.as_raw(),
                colour: texture(&r.colour, RGBA16_FLOAT, frame.render, 0, READ),
                depth: texture(&r.depth, R32_FLOAT, frame.render, 0, READ),
                motion_vectors: texture(&r.motion, RG16_FLOAT, frame.render, 0, READ),
                exposure: NONE,
                reactive: r.reactive.as_ref().map_or(NONE, |reactive| texture(reactive, R8_UNORM, frame.render, 0, READ)),
                transparency_and_composition: NONE,
                output: texture(&r.output, RGBA16_FLOAT, frame.output_size, USAGE_UAV, UNORDERED_ACCESS),
                jitter_offset: frame.shift,
                // Pixels: FSR divides by the render size itself.
                motion_vector_scale: [1.0, 1.0],
                render_size: [frame.render.0, frame.render.1],
                upscale_size: [frame.output_size.0, frame.output_size.1],
                enable_sharpening: true,
                sharpness: SHARPNESS,
                frame_time_delta: frame.dt * 1000.0,
                pre_exposure: 1.0,
                reset: frame.reset || fresh,
                camera_near: frame.near,
                camera_far: 1.0e6,
                camera_fov_angle_vertical: frame.fov_y,
                view_space_to_meters_factor: 1.0,
                flags: 0,
            };
            let done = (self.dispatch)(&mut context.context, &dispatch.header);
            if done != 0 {
                return Err(format!("fsr: dispatching failed (result {done})"));
            }
            Ok(())
        }
    }

    impl Drop for Fsr {
        fn drop(&mut self) {
            if let Some(mut context) = self.context.take() {
                unsafe { (self.destroy)(&mut context.context, std::ptr::null()) };
            }
        }
    }

    trait WideNul {
        fn encode_wide_nul(&self) -> Vec<u16>;
    }

    impl WideNul for std::ffi::OsStr {
        fn encode_wide_nul(&self) -> Vec<u16> {
            use std::os::windows::ffi::OsStrExt;
            self.encode_wide().chain(std::iter::once(0)).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_jitter() {
        assert_eq!(render_size((2560, 1440), 1.5), (1707, 960));
        assert_eq!(render_size((2560, 1440), 1.0), (2560, 1440));
        // Within the pixel, and a cycle of eight at native.
        for i in 0..64 {
            let [x, y] = jitter(i, 1.5, 8);
            assert!(x.abs() <= 0.5 && y.abs() <= 0.5);
        }
        assert_eq!(jitter(0, 1.0, 8), jitter(8, 1.0, 8));
        assert_ne!(jitter(0, 1.0, 32), jitter(8, 1.0, 32), "thirty-two phases for Ray Reconstruction");
        assert_ne!(jitter(0, 1.5, 8), jitter(8, 1.5, 8), "eighteen phases at quality");
        assert_eq!(jitter(0, 1.0, 8), [0.0, 1.0 / 3.0 - 0.5]);
    }
}
