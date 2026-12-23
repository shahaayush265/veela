//! Runtime VA-API hardware video decoding helper matched to `libplacebo`'s active GPU.
//!
//! Creates an `AV_HWDEVICE_TYPE_VAAPI` context only on the DRM render node whose PCI vendor
//! matches the Vulkan presenter (ensuring zero-copy DMA-BUF via `pl_map_avframe_ex`).
//! Falls back silently to multi-threaded software decode whenever drivers or codec profiles
//! are unavailable.

use ffmpeg_sys_next::{
    AVBufferRef, AVCodecContext, AVHWDeviceType, AVPixelFormat, av_buffer_ref, av_buffer_unref,
    av_hwdevice_ctx_create,
};
use std::ffi::CString;
use std::path::Path;

/// Owned `AVBufferRef*` referencing an initialized VA-API hardware device context.
pub struct VaapiDevice {
    ptr: *mut AVBufferRef,
    render_node: String,
}

impl std::fmt::Debug for VaapiDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaapiDevice")
            .field("render_node", &self.render_node)
            .finish()
    }
}

#[allow(unsafe_code)]
unsafe impl Send for VaapiDevice {}

fn has_vaapi_driver(vendor: Option<&str>) -> bool {
    const DRI_DIRS: [&str; 3] = [
        "/usr/lib/x86_64-linux-gnu/dri",
        "/usr/lib64/dri",
        "/usr/lib/dri",
    ];
    let exists_any = |file: &str| {
        DRI_DIRS
            .iter()
            .any(|dir| Path::new(dir).join(file).exists())
    };
    if let Ok(custom) = std::env::var("LIBVA_DRIVER_NAME")
        && !custom.trim().is_empty()
    {
        return exists_any(&format!("{}_drv_video.so", custom.trim()));
    }
    match vendor {
        Some("0x8086") => exists_any("iHD_drv_video.so") || exists_any("i965_drv_video.so"),
        Some("0x1002") => exists_any("radeonsi_drv_video.so"),
        Some("0x10de") => exists_any("nvidia_drv_video.so") || exists_any("nouveau_drv_video.so"),
        _ => true,
    }
}

impl VaapiDevice {
    /// Attempts to open a VA-API device on the DRM render node matching `preferred_vendor_id`
    /// (e.g., `0x8086` for Intel, `0x1002` for AMD). Pass `0` to try the first available node.
    /// Respects `VEELA_HWDEC=sw` to force software decoding.
    pub fn try_open(preferred_vendor_id: u32) -> Option<Self> {
        if std::env::var("VEELA_HWDEC").is_ok_and(|v| v.eq_ignore_ascii_case("sw") || v == "0") {
            return None;
        }
        let target_vendor =
            (preferred_vendor_id != 0).then(|| format!("0x{preferred_vendor_id:04x}"));
        let mut nodes: Vec<(String, Option<String>)> = std::fs::read_dir("/dev/dri")
            .ok()?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if !name.starts_with("renderD") {
                    return None;
                }
                let vendor =
                    std::fs::read_to_string(format!("/sys/class/drm/{name}/device/vendor"))
                        .ok()
                        .map(|s| s.trim().to_ascii_lowercase());
                Some((format!("/dev/dri/{name}"), vendor))
            })
            .collect();
        nodes.sort_by(|a, b| a.0.cmp(&b.0));

        // Prefer exact vendor match first so DMA-BUF stays on the same GPU as libplacebo.
        let ordered: Vec<(String, Option<String>)> = if let Some(ref want) = target_vendor {
            nodes
                .into_iter()
                .filter(|(_, v)| v.as_deref() == Some(want.as_str()))
                .collect()
        } else {
            nodes
        };

        for (node, vendor) in ordered {
            if !Path::new(&node).exists() || !has_vaapi_driver(vendor.as_deref()) {
                continue;
            }
            let Ok(c_node) = CString::new(node.as_str()) else {
                continue;
            };
            let mut dev_ctx: *mut AVBufferRef = std::ptr::null_mut();
            #[allow(unsafe_code)]
            let rc = unsafe {
                av_hwdevice_ctx_create(
                    &mut dev_ctx,
                    AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
                    c_node.as_ptr(),
                    std::ptr::null_mut(),
                    0,
                )
            };
            if rc == 0 && !dev_ctx.is_null() {
                return Some(Self {
                    ptr: dev_ctx,
                    render_node: node,
                });
            }
            if !dev_ctx.is_null() {
                #[allow(unsafe_code)]
                unsafe {
                    av_buffer_unref(&mut dev_ctx);
                }
            }
        }
        None
    }

    pub fn render_node(&self) -> &str {
        &self.render_node
    }

    /// Attaches this VA-API device context and format selector callback onto `ctx`.
    ///
    /// # Safety
    /// `raw_ctx` must be a valid unopened `AVCodecContext*`.
    #[allow(unsafe_code)]
    pub unsafe fn attach_to_decoder(&self, raw_ctx: *mut AVCodecContext) -> bool {
        if raw_ctx.is_null() || self.ptr.is_null() {
            return false;
        }
        let cloned = unsafe { av_buffer_ref(self.ptr) };
        if cloned.is_null() {
            return false;
        }
        unsafe {
            (*raw_ctx).hw_device_ctx = cloned;
            (*raw_ctx).get_format = Some(vaapi_get_format);
        }
        true
    }
}

impl Drop for VaapiDevice {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                av_buffer_unref(&mut self.ptr);
            }
        }
    }
}

#[allow(unsafe_code)]
unsafe extern "C" fn vaapi_get_format(
    _ctx: *mut AVCodecContext,
    pix_fmts: *const AVPixelFormat,
) -> AVPixelFormat {
    if pix_fmts.is_null() {
        return AVPixelFormat::AV_PIX_FMT_NONE;
    }
    let mut cur = pix_fmts;
    let mut fallback = AVPixelFormat::AV_PIX_FMT_NONE;
    unsafe {
        while *cur != AVPixelFormat::AV_PIX_FMT_NONE {
            let fmt = *cur;
            if fmt == AVPixelFormat::AV_PIX_FMT_VAAPI {
                return fmt;
            }
            if fallback == AVPixelFormat::AV_PIX_FMT_NONE {
                fallback = fmt;
            }
            cur = cur.add(1);
        }
    }
    fallback
}
