//! `libplacebo 7.x` Vulkan HDR tone-mapping and Wayland `wl_subsurface` video presenter.
//!
//! Renders decoded FFmpeg `AVFrame`s directly through `pl_map_avframe_ex` + `pl_render_image`
//! onto an isolated Wayland subsurface positioned beneath GPUI's transparent overlay window,
//! using `wp_viewporter` for pixel-exact fractional DPI scaling and `pl_rect2df_aspect_copy`
//! to scale smoothly to maximized and fullscreen viewports.

pub mod embedded;
pub use embedded::EmbeddedFramePresenter;

use std::ffi::c_void;
#[cfg(all(feature = "placebo-native", target_os = "linux"))]
use std::ffi::{CStr, c_char, c_int};
#[cfg(all(feature = "placebo-native", target_os = "linux"))]
use std::ptr::NonNull;
use vl_core::{PresentationMode, RvError, RvResult, VideoPresenter};

/// Single monochrome alpha glyph overlay passed to `libplacebo`'s `PL_OVERLAY_MONOCHROME`.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct SubOverlayPart {
    pub dst_x: i32,
    pub dst_y: i32,
    pub w: i32,
    pub h: i32,
    pub color: [f32; 4],
    pub alpha: *const u8,
}

/// Physical-pixel rounded rectangle receiving GPU Acrylic backdrop blur inside `libplacebo`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct BlurRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    pub alpha: f32,
}

/// Aspect ratio override modes matching VLC's `Video → Aspect Ratio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AspectMode {
    #[default]
    Auto = 0,
    Ratio16x9 = 1,
    Ratio4x3 = 2,
    Ratio21x9 = 3,
    Ratio16x10 = 4,
    FillStretch = 5,
}

impl AspectMode {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Ratio16x9,
        Self::Ratio4x3,
        Self::Ratio21x9,
        Self::Ratio16x10,
        Self::FillStretch,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Default",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::Ratio21x9 => "21:9",
            Self::Ratio16x10 => "16:10",
            Self::FillStretch => "Fill",
        }
    }
}

/// Crop ratio override modes matching VLC's `Video → Crop`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropMode {
    #[default]
    None = 0,
    Ratio16x9 = 1,
    Ratio4x3 = 2,
    Ratio21x9 = 3,
    Ratio1x1 = 4,
    Ratio235 = 5,
}

impl CropMode {
    pub const ALL: [Self; 6] = [
        Self::None,
        Self::Ratio16x9,
        Self::Ratio4x3,
        Self::Ratio21x9,
        Self::Ratio1x1,
        Self::Ratio235,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Default",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::Ratio21x9 => "21:9",
            Self::Ratio1x1 => "1:1",
            Self::Ratio235 => "2.35:1",
        }
    }
}

/// Full VLC-class video geometry settings applied live inside `libplacebo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoGeometry {
    pub aspect: AspectMode,
    pub crop: CropMode,
    /// Quarter-turns clockwise (`0..=3` → 0°, 90°, 180°, 270°).
    pub rotation: u8,
    pub flip_h: bool,
    pub flip_v: bool,
    pub zoom: f32,
}

impl Default for VideoGeometry {
    fn default() -> Self {
        Self {
            aspect: AspectMode::Auto,
            crop: CropMode::None,
            rotation: 0,
            flip_h: false,
            flip_v: false,
            zoom: 1.0,
        }
    }
}

/// Real-time color grading controls mapped straight into `libplacebo`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorAdjustments {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub gamma: f32,
    pub hue: f32,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            gamma: 1.0,
            hue: 0.0,
        }
    }
}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
#[allow(unsafe_code)]
unsafe extern "C" {
    fn vl_placebo_probe_gpu(name_out: *mut c_char, name_cap: usize) -> c_int;
    fn vl_placebo_create_wayland(
        wl_display_ptr: *mut c_void,
        wl_surface_ptr: *mut c_void,
        phys_width: c_int,
        phys_height: c_int,
        logical_width: c_int,
        logical_height: c_int,
        scale_factor: f32,
    ) -> *mut c_void;
    fn vl_placebo_has_viewporter(ctx: *mut c_void) -> c_int;
    fn vl_placebo_gpu_vendor_id(ctx: *mut c_void) -> u32;
    fn vl_placebo_gpu_name(ctx: *mut c_void, out: *mut c_char, cap: usize) -> c_int;
    fn vl_placebo_render_avframe_subs_ex(
        ctx: *mut c_void,
        av_frame: *const c_void,
        subs: *const SubOverlayPart,
        sub_count: usize,
        sub_dim: f32,
        reuse_cached_subs: c_int,
    ) -> c_int;
    fn vl_placebo_clear(ctx: *mut c_void) -> c_int;
    fn vl_placebo_resize(
        ctx: *mut c_void,
        phys_width: c_int,
        phys_height: c_int,
        logical_width: c_int,
        logical_height: c_int,
        scale_factor: f32,
    ) -> c_int;
    fn vl_placebo_set_geometry(
        ctx: *mut c_void,
        aspect_mode: c_int,
        crop_mode: c_int,
        rotation: c_int,
        flip_h: c_int,
        flip_v: c_int,
        zoom_factor: f32,
    );
    fn vl_placebo_set_color_adj(
        ctx: *mut c_void,
        brightness: f32,
        contrast: f32,
        saturation: f32,
        gamma: f32,
        hue: f32,
    );
    fn vl_placebo_set_blur(ctx: *mut c_void, enabled: c_int, rects: *const BlurRect, count: usize);
    fn vl_placebo_load_shader(ctx: *mut c_void, text: *const u8, len: usize) -> c_int;
    fn vl_placebo_destroy(ctx: *mut c_void);
}

/// Viewport geometry carrying both physical swapchain size and Wayland logical size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportSize {
    pub phys_width: u32,
    pub phys_height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub scale_factor: f32,
}

impl ViewportSize {
    /// Computes physical swapchain pixels cleanly from logical dimensions and DPI scale.
    pub fn from_logical(logical_w: f32, logical_h: f32, scale_factor: f32) -> Self {
        let s = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let lw = logical_w.round().max(1.0) as u32;
        let lh = logical_h.round().max(1.0) as u32;
        let pw = (logical_w * s).round().max(1.0) as u32;
        let ph = (logical_h * s).round().max(1.0) as u32;
        Self {
            phys_width: pw,
            phys_height: ph,
            logical_width: lw,
            logical_height: lh,
            scale_factor: s,
        }
    }
}

/// Probes Vulkan + `libplacebo` initialization without a window and returns the chosen GPU name.
#[cfg(all(feature = "placebo-native", target_os = "linux"))]
pub fn probe_gpu_name() -> RvResult<String> {
    let mut buf = [0_u8; 256];
    #[allow(unsafe_code)]
    let rc = unsafe { vl_placebo_probe_gpu(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return Err(RvError::BackendUnavailable {
            backend: "libplacebo",
            reason: "Vulkan initialization failed",
        });
    }
    let name = CStr::from_bytes_until_nul(&buf)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown-gpu".into());
    Ok(name)
}

#[cfg(not(all(feature = "placebo-native", target_os = "linux")))]
pub fn probe_gpu_name() -> RvResult<String> {
    Err(unavailable_error("libplacebo"))
}

#[cfg(not(all(feature = "placebo-native", target_os = "linux")))]
fn unavailable_error(backend: &'static str) -> RvError {
    let reason = if cfg!(feature = "placebo-native") {
        "native Wayland/libplacebo rendering is only available on Linux"
    } else {
        "compile with --features placebo-native"
    };
    RvError::BackendUnavailable { backend, reason }
}

/// Wayland `wl_subsurface` + Vulkan `libplacebo` video presenter.
#[cfg(all(feature = "placebo-native", target_os = "linux"))]
pub struct PlaceboWaylandPresenter {
    ctx: NonNull<c_void>,
    viewport: ViewportSize,
    has_viewporter: bool,
}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
#[allow(unsafe_code)]
unsafe impl Send for PlaceboWaylandPresenter {}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
impl std::fmt::Debug for PlaceboWaylandPresenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceboWaylandPresenter")
            .field("viewport", &self.viewport)
            .field("has_viewporter", &self.has_viewporter)
            .finish()
    }
}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
impl PlaceboWaylandPresenter {
    /// Attaches a desync `wl_subsurface` directly beneath `(wl_display, wl_surface)`.
    ///
    /// # Safety
    /// `wl_display_ptr` and `wl_surface_ptr` must remain valid for the lifetime of this presenter.
    #[allow(unsafe_code)]
    pub unsafe fn new_wayland(
        wl_display_ptr: *mut c_void,
        wl_surface_ptr: *mut c_void,
        viewport: ViewportSize,
    ) -> RvResult<Self> {
        let raw = unsafe {
            vl_placebo_create_wayland(
                wl_display_ptr,
                wl_surface_ptr,
                viewport.phys_width as c_int,
                viewport.phys_height as c_int,
                viewport.logical_width as c_int,
                viewport.logical_height as c_int,
                viewport.scale_factor,
            )
        };
        let ctx = NonNull::new(raw).ok_or(RvError::BackendUnavailable {
            backend: "libplacebo-wayland",
            reason: "failed to attach wl_subsurface or create Vulkan swapchain",
        })?;
        let has_viewporter = unsafe { vl_placebo_has_viewporter(ctx.as_ptr()) } == 1;
        Ok(Self {
            ctx,
            viewport,
            has_viewporter,
        })
    }

    /// Returns whether the compositor bound `wp_viewporter` for exact fractional scaling.
    pub fn has_viewporter(&self) -> bool {
        self.has_viewporter
    }

    /// Resizes both Wayland logical destination (`wp_viewport`) and physical Vulkan swapchain.
    #[allow(unsafe_code)]
    pub fn resize_viewport(&mut self, viewport: ViewportSize) -> RvResult<()> {
        if viewport == self.viewport {
            return Ok(());
        }
        let rc = unsafe {
            vl_placebo_resize(
                self.ctx.as_ptr(),
                viewport.phys_width as c_int,
                viewport.phys_height as c_int,
                viewport.logical_width as c_int,
                viewport.logical_height as c_int,
                viewport.scale_factor,
            )
        };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libplacebo resize failed (code {rc})"
            )));
        }
        self.viewport = viewport;
        Ok(())
    }

    /// Returns the PCI vendor ID of the selected Vulkan GPU (e.g., `0x8086` Intel, `0x10de` NVIDIA).
    #[allow(unsafe_code)]
    pub fn gpu_vendor_id(&self) -> u32 {
        unsafe { vl_placebo_gpu_vendor_id(self.ctx.as_ptr()) }
    }

    /// Returns the device name of the selected Vulkan GPU.
    #[allow(unsafe_code)]
    pub fn gpu_name(&self) -> String {
        let mut buf = [0_u8; 256];
        let rc =
            unsafe { vl_placebo_gpu_name(self.ctx.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if rc != 0 {
            return String::new();
        }
        unsafe { CStr::from_ptr(buf.as_ptr().cast()) }
            .to_string_lossy()
            .into_owned()
    }

    /// Maps and presents a decoded `AVFrame*` with native-DPI subtitle overlays composited in `libplacebo`.
    /// When `reuse_cached_subs` is true, skips atlas packing and GPU upload completely.
    ///
    /// # Safety
    /// `av_frame_ptr` must be a valid `const AVFrame*` (or null to re-present the last frame),
    /// and every `SubOverlayPart::alpha` pointer must stay valid for `w * h` bytes during the call.
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe_with_subs_cached(
        &mut self,
        av_frame_ptr: *const c_void,
        subs: &[SubOverlayPart],
        sub_dim: f32,
        reuse_cached_subs: bool,
    ) -> RvResult<()> {
        let rc = unsafe {
            vl_placebo_render_avframe_subs_ex(
                self.ctx.as_ptr(),
                av_frame_ptr,
                subs.as_ptr(),
                subs.len(),
                sub_dim,
                i32::from(reuse_cached_subs),
            )
        };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libplacebo render failed (code {rc})"
            )));
        }
        Ok(())
    }

    /// Maps and presents a decoded `AVFrame*` with fresh subtitle overlay upload.
    ///
    /// # Safety
    /// Same safety requirements as `render_avframe_with_subs_cached`.
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe_with_subs(
        &mut self,
        av_frame_ptr: *const c_void,
        subs: &[SubOverlayPart],
        sub_dim: f32,
    ) -> RvResult<()> {
        unsafe { self.render_avframe_with_subs_cached(av_frame_ptr, subs, sub_dim, false) }
    }

    /// Maps and presents a decoded `AVFrame*` through `libplacebo` (`pl_map_avframe_ex`).
    ///
    /// # Safety
    /// `av_frame_ptr` must be a valid `const AVFrame*` (or null to re-present the last frame).
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe(&mut self, av_frame_ptr: *const c_void) -> RvResult<()> {
        unsafe { self.render_avframe_with_subs(av_frame_ptr, &[], 1.0) }
    }

    /// Clears the subsurface back to solid black (when stopped/idle).
    #[allow(unsafe_code)]
    pub fn clear(&mut self) -> RvResult<()> {
        let rc = unsafe { vl_placebo_clear(self.ctx.as_ptr()) };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libplacebo clear failed (code {rc})"
            )));
        }
        Ok(())
    }

    /// Updates live aspect ratio, crop, rotation, flip, and zoom geometry.
    #[allow(unsafe_code)]
    pub fn set_geometry(&mut self, geom: VideoGeometry) {
        unsafe {
            vl_placebo_set_geometry(
                self.ctx.as_ptr(),
                geom.aspect as c_int,
                geom.crop as c_int,
                c_int::from(geom.rotation % 4),
                c_int::from(geom.flip_h),
                c_int::from(geom.flip_v),
                geom.zoom,
            );
        }
    }

    /// Updates live brightness, contrast, saturation, gamma, and hue.
    #[allow(unsafe_code)]
    pub fn set_color_adjustments(&mut self, adj: ColorAdjustments) {
        unsafe {
            vl_placebo_set_color_adj(
                self.ctx.as_ptr(),
                adj.brightness,
                adj.contrast,
                adj.saturation,
                adj.gamma,
                adj.hue,
            );
        }
    }

    /// Updates the active rounded rectangles blurred by the GPU Acrylic backdrop pass.
    #[allow(unsafe_code)]
    pub fn set_blur(&mut self, enabled: bool, rects: &[BlurRect]) {
        unsafe {
            vl_placebo_set_blur(
                self.ctx.as_ptr(),
                i32::from(enabled),
                if rects.is_empty() {
                    std::ptr::null()
                } else {
                    rects.as_ptr()
                },
                rects.len(),
            );
        }
    }

    /// Loads (or clears with empty string) an mpv/`libplacebo` `.glsl` user shader hook.
    #[allow(unsafe_code)]
    pub fn load_user_shader(&mut self, source: &str) -> RvResult<()> {
        let rc =
            unsafe { vl_placebo_load_shader(self.ctx.as_ptr(), source.as_ptr(), source.len()) };
        if rc != 0 {
            return Err(RvError::InvalidOperation(format!(
                "libplacebo shader compile failed (code {rc})"
            )));
        }
        Ok(())
    }
}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
impl Drop for PlaceboWaylandPresenter {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        unsafe { vl_placebo_destroy(self.ctx.as_ptr()) };
    }
}

#[cfg(all(feature = "placebo-native", target_os = "linux"))]
impl VideoPresenter for PlaceboWaylandPresenter {
    fn mode(&self) -> PresentationMode {
        PresentationMode::NativeSubsurface
    }

    fn resize(&mut self, width: u32, height: u32, scale_factor: f32) -> RvResult<()> {
        let s = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let viewport = ViewportSize {
            phys_width: width.max(1),
            phys_height: height.max(1),
            logical_width: (width as f32 / s).round().max(1.0) as u32,
            logical_height: (height as f32 / s).round().max(1.0) as u32,
            scale_factor: s,
        };
        self.resize_viewport(viewport)
    }

    fn supports_hdr_passthrough(&self) -> bool {
        true
    }

    #[allow(unsafe_code)]
    fn present(&mut self) -> RvResult<()> {
        unsafe { self.render_avframe(std::ptr::null()) }
    }
}

/// Cross-platform placeholder when the Linux Wayland/libplacebo backend is unavailable.
#[cfg(not(all(feature = "placebo-native", target_os = "linux")))]
#[derive(Debug)]
pub struct PlaceboWaylandPresenter;

#[cfg(not(all(feature = "placebo-native", target_os = "linux")))]
impl PlaceboWaylandPresenter {
    /// Always fails because the native Wayland/libplacebo backend is Linux-only.
    ///
    /// # Safety
    /// No pointers are dereferenced by this fallback.
    #[allow(unsafe_code)]
    pub unsafe fn new_wayland(
        _wl_display_ptr: *mut c_void,
        _wl_surface_ptr: *mut c_void,
        _viewport: ViewportSize,
    ) -> RvResult<Self> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    pub fn has_viewporter(&self) -> bool {
        false
    }

    pub fn resize_viewport(&mut self, _viewport: ViewportSize) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    pub fn gpu_vendor_id(&self) -> u32 {
        0
    }

    pub fn gpu_name(&self) -> String {
        String::new()
    }

    /// # Safety
    /// No pointers are dereferenced by this fallback.
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe_with_subs_cached(
        &mut self,
        _av_frame_ptr: *const c_void,
        _subs: &[SubOverlayPart],
        _sub_dim: f32,
        _reuse_cached_subs: bool,
    ) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    /// # Safety
    /// No pointers are dereferenced by this fallback.
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe_with_subs(
        &mut self,
        _av_frame_ptr: *const c_void,
        _subs: &[SubOverlayPart],
        _sub_dim: f32,
    ) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    /// # Safety
    /// No pointers are dereferenced by this fallback.
    #[allow(unsafe_code)]
    pub unsafe fn render_avframe(&mut self, _av_frame_ptr: *const c_void) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    pub fn clear(&mut self) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    pub fn set_geometry(&mut self, _geom: VideoGeometry) {}

    pub fn set_color_adjustments(&mut self, _adj: ColorAdjustments) {}

    pub fn set_blur(&mut self, _enabled: bool, _rects: &[BlurRect]) {}

    pub fn load_user_shader(&mut self, _source: &str) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }
}

#[cfg(not(all(feature = "placebo-native", target_os = "linux")))]
impl VideoPresenter for PlaceboWaylandPresenter {
    fn mode(&self) -> PresentationMode {
        PresentationMode::NativeSubsurface
    }

    fn resize(&mut self, _width: u32, _height: u32, _scale_factor: f32) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }

    fn supports_hdr_passthrough(&self) -> bool {
        false
    }

    fn present(&mut self) -> RvResult<()> {
        Err(unavailable_error("libplacebo-wayland"))
    }
}

/// Headless no-op presenter used during CI/unit tests.
#[derive(Debug, Default)]
pub struct NullPresenter {
    mode: PresentationMode,
    size: (u32, u32),
}

impl NullPresenter {
    pub fn new(mode: PresentationMode) -> Self {
        Self { mode, size: (0, 0) }
    }
}

impl VideoPresenter for NullPresenter {
    fn mode(&self) -> PresentationMode {
        self.mode
    }

    fn resize(&mut self, width: u32, height: u32, _scale_factor: f32) -> RvResult<()> {
        self.size = (width, height);
        Ok(())
    }

    fn supports_hdr_passthrough(&self) -> bool {
        matches!(self.mode, PresentationMode::NativeSubsurface)
    }

    fn present(&mut self) -> RvResult<()> {
        Ok(())
    }
}

/// Checks whether native `libplacebo` rendering was compiled into this binary.
pub fn check_availability() -> RvResult<()> {
    if cfg!(all(feature = "placebo-native", target_os = "linux")) {
        Ok(())
    } else {
        Err(RvError::BackendUnavailable {
            backend: "vl-render",
            reason: "native libplacebo Wayland presenter requires feature `placebo-native` on Linux",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::ViewportSize;

    #[test]
    fn fractional_scale_preserves_exact_logical_and_physical_sizes() {
        let vp = ViewportSize::from_logical(1536.0, 864.0, 1.25);
        assert_eq!(vp.logical_width, 1536);
        assert_eq!(vp.logical_height, 864);
        assert_eq!(vp.phys_width, 1920);
        assert_eq!(vp.phys_height, 1080);
    }

    #[cfg(all(feature = "placebo-native", target_os = "linux"))]
    #[test]
    fn placebo_vulkan_initializes_on_host_gpu() {
        let gpu = super::probe_gpu_name().expect("libplacebo Vulkan probe should succeed");
        assert!(!gpu.is_empty());
    }
}
