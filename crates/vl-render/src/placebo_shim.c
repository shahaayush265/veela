#define VK_USE_PLATFORM_WAYLAND_KHR 1

#include <libplacebo/dispatch.h>
#include <libplacebo/log.h>
#include <libplacebo/renderer.h>
#include <libplacebo/shaders/custom.h>
#include <libplacebo/swapchain.h>
#include <libplacebo/utils/libav.h>
#include <libplacebo/vulkan.h>
#include <libavutil/frame.h>
#include <libavutil/pixdesc.h>
#include <wayland-client.h>

#include "viewporter-client-protocol.h"

#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VL_MAX_BLUR_RECTS 16

struct vl_blur_rect {
    float x;
    float y;
    float w;
    float h;
    float radius;
    float alpha;
};

struct vl_placebo_ctx {
    pl_log log;
    pl_vk_inst vk_inst;
    pl_vulkan vk;
    pl_swapchain sw;
    pl_renderer renderer;
    pl_dispatch dp;
    VkSurfaceKHR vk_surface;

    /* GPU Acrylic rounded-rect backdrop blur state (1/4-res separable Gaussian). */
    pl_tex scene_tex;
    pl_tex blur_a;
    pl_tex blur_b;
    int blur_w;
    int blur_h;
    int blur_enabled;
    int blur_warned;
    int blur_cache_valid;
    struct vl_blur_rect blur_rects[VL_MAX_BLUR_RECTS];
    size_t blur_rect_count;

    /* Isolated Wayland subsurface state (owned queue prevents interfering with GPUI). */
    struct wl_display *display;
    struct wl_surface *parent_surface;
    struct wl_event_queue *queue;
    void *display_wrapper;
    struct wl_registry *registry;
    struct wl_compositor *compositor;
    struct wl_subcompositor *subcompositor;
    struct wp_viewporter *viewporter;
    struct wl_surface *video_surface;
    struct wl_subsurface *subsurface;
    struct wp_viewport *viewport;

    /* Reusable GPU upload textures for pl_map_avframe_ex (non-hwdec frames). */
    pl_tex upload_tex[4];
    AVFrame *last_frame;

    /* Reusable R8 subtitle glyph atlas & cached overlay for PL_OVERLAY_MONOCHROME. */
    pl_tex sub_atlas;
    int sub_atlas_w;
    int sub_atlas_h;
    uint8_t *sub_cpu_buf;
    size_t sub_cpu_cap;
    struct pl_overlay sub_overlay_cached;
    struct pl_overlay_part *sub_parts_cached;
    int sub_parts_cached_valid;

    /* Selected Vulkan GPU metadata for matched VA-API hwdec selection and Nerd Stats. */
    uint32_t gpu_vendor_id;
    char gpu_name[256];

    /* Live color adjustments & optional custom mpv/libplacebo GLSL hook shader chain. */
    struct pl_color_adjustment color_adj;
    const struct pl_hook *user_hooks[8];
    int num_user_hooks;

    /* VLC-class video geometry controls. */
    int aspect_mode;   /* 0=auto, 1=16:9, 2=4:3, 3=21:9, 4=16:10, 5=fill/stretch */
    int crop_mode;     /* 0=none, 1=16:9, 2=4:3, 3=21:9, 4=1:1, 5=2.35:1 */
    int rotation;      /* 0=0, 1=90, 2=180, 3=270 */
    int flip_h;
    int flip_v;
    float zoom_factor; /* 1.0 = fit, >1.0 zoom in, <1.0 shrink */

    int phys_width;
    int phys_height;
    int logical_width;
    int logical_height;
    int buffer_scale;
};

static void registry_global(
    void *data,
    struct wl_registry *registry,
    uint32_t name,
    const char *interface,
    uint32_t version
) {
    struct vl_placebo_ctx *ctx = (struct vl_placebo_ctx *)data;
    if (strcmp(interface, wl_compositor_interface.name) == 0) {
        uint32_t v = version < 4 ? version : 4;
        ctx->compositor = wl_registry_bind(registry, name, &wl_compositor_interface, v);
    } else if (strcmp(interface, wl_subcompositor_interface.name) == 0) {
        ctx->subcompositor = wl_registry_bind(registry, name, &wl_subcompositor_interface, 1);
    } else if (strcmp(interface, wp_viewporter_interface.name) == 0) {
        ctx->viewporter = wl_registry_bind(registry, name, &wp_viewporter_interface, 1);
    }
}

static void registry_global_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}

static const struct wl_registry_listener REGISTRY_LISTENER = {
    .global = registry_global,
    .global_remove = registry_global_remove,
};

static void destroy_wayland_objects(struct vl_placebo_ctx *ctx) {
    if (ctx->viewport) {
        wp_viewport_destroy(ctx->viewport);
        ctx->viewport = NULL;
    }
    if (ctx->subsurface) {
        wl_subsurface_destroy(ctx->subsurface);
        ctx->subsurface = NULL;
    }
    if (ctx->video_surface) {
        wl_surface_destroy(ctx->video_surface);
        ctx->video_surface = NULL;
    }
    if (ctx->viewporter) {
        wp_viewporter_destroy(ctx->viewporter);
        ctx->viewporter = NULL;
    }
    if (ctx->subcompositor) {
        wl_subcompositor_destroy(ctx->subcompositor);
        ctx->subcompositor = NULL;
    }
    if (ctx->compositor) {
        wl_compositor_destroy(ctx->compositor);
        ctx->compositor = NULL;
    }
    if (ctx->registry) {
        wl_registry_destroy(ctx->registry);
        ctx->registry = NULL;
    }
    if (ctx->display_wrapper) {
        wl_proxy_wrapper_destroy(ctx->display_wrapper);
        ctx->display_wrapper = NULL;
    }
    if (ctx->queue) {
        wl_event_queue_destroy(ctx->queue);
        ctx->queue = NULL;
    }
}

static void apply_surface_geometry(struct vl_placebo_ctx *ctx, int logical_w, int logical_h, float scale_factor) {
    if (!ctx->compositor || !ctx->video_surface) {
        return;
    }
    int lw = logical_w > 0 ? logical_w : 1;
    int lh = logical_h > 0 ? logical_h : 1;
    ctx->logical_width = lw;
    ctx->logical_height = lh;

    if (ctx->viewport) {
        /* wp_viewport handles fractional scaling (1.25x, 1.5x, etc.) pixel-accurately. */
        wl_surface_set_buffer_scale(ctx->video_surface, 1);
        wp_viewport_set_destination(ctx->viewport, lw, lh);
    } else {
        int new_scale = (int)ceilf(scale_factor >= 1.0f ? scale_factor : 1.0f);
        ctx->buffer_scale = new_scale;
        wl_surface_set_buffer_scale(ctx->video_surface, ctx->buffer_scale);
    }

    struct wl_region *opaque = wl_compositor_create_region(ctx->compositor);
    wl_region_add(opaque, 0, 0, lw, lh);
    wl_surface_set_opaque_region(ctx->video_surface, opaque);
    wl_region_destroy(opaque);
}

int vl_placebo_probe_gpu(char *name_out, size_t name_cap) {
    pl_log log = pl_log_create(PL_API_VER, pl_log_params(
        .log_level = PL_LOG_WARN
    ));
    pl_vk_inst inst = pl_vk_inst_create(log, pl_vk_inst_params());
    if (!inst) {
        pl_log_destroy(&log);
        return -1;
    }
    pl_vulkan vk = pl_vulkan_create(log, pl_vulkan_params(
        .instance = inst->instance,
        .get_proc_addr = inst->get_proc_addr,
        .allow_software = true,
        .async_transfer = true,
        .async_compute = true
    ));
    if (!vk) {
        pl_vk_inst_destroy(&inst);
        pl_log_destroy(&log);
        return -2;
    }
    if (name_out && name_cap > 0) {
        VkPhysicalDeviceProperties props;
        PFN_vkGetPhysicalDeviceProperties get_props =
            (PFN_vkGetPhysicalDeviceProperties)inst->get_proc_addr(
                inst->instance, "vkGetPhysicalDeviceProperties"
            );
        if (get_props) {
            get_props(vk->phys_device, &props);
            snprintf(name_out, name_cap, "%s", props.deviceName);
        } else {
            snprintf(name_out, name_cap, "unknown-vulkan-gpu");
        }
    }
    pl_vulkan_destroy(&vk);
    pl_vk_inst_destroy(&inst);
    pl_log_destroy(&log);
    return 0;
}

struct vl_placebo_ctx *vl_placebo_create_wayland(
    void *wl_display_ptr,
    void *wl_surface_ptr,
    int phys_width,
    int phys_height,
    int logical_width,
    int logical_height,
    float scale_factor
) {
    if (!wl_display_ptr || !wl_surface_ptr) {
        return NULL;
    }
    struct vl_placebo_ctx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) {
        return NULL;
    }

    ctx->display = (struct wl_display *)wl_display_ptr;
    ctx->parent_surface = (struct wl_surface *)wl_surface_ptr;
    ctx->phys_width = phys_width > 0 ? phys_width : 1280;
    ctx->phys_height = phys_height > 0 ? phys_height : 720;
    ctx->logical_width = logical_width > 0 ? logical_width : 1280;
    ctx->logical_height = logical_height > 0 ? logical_height : 720;
    ctx->buffer_scale = 1;
    ctx->color_adj = pl_color_adjustment_neutral;
    ctx->zoom_factor = 1.0f;

    ctx->queue = wl_display_create_queue(ctx->display);
    if (!ctx->queue) {
        goto fail;
    }
    ctx->display_wrapper = wl_proxy_create_wrapper(ctx->display);
    if (!ctx->display_wrapper) {
        goto fail;
    }
    wl_proxy_set_queue((struct wl_proxy *)ctx->display_wrapper, ctx->queue);
    ctx->registry = wl_display_get_registry((struct wl_display *)ctx->display_wrapper);
    if (!ctx->registry) {
        goto fail;
    }
    wl_registry_add_listener(ctx->registry, &REGISTRY_LISTENER, ctx);
    if (wl_display_roundtrip_queue(ctx->display, ctx->queue) < 0) {
        goto fail;
    }
    if (!ctx->compositor || !ctx->subcompositor) {
        goto fail;
    }

    ctx->video_surface = wl_compositor_create_surface(ctx->compositor);
    if (!ctx->video_surface) {
        goto fail;
    }

    if (ctx->viewporter) {
        ctx->viewport = wp_viewporter_get_viewport(ctx->viewporter, ctx->video_surface);
    }

    /* Empty input region so all clicks, drags, and hovers hit GPUI directly. */
    struct wl_region *empty = wl_compositor_create_region(ctx->compositor);
    wl_surface_set_input_region(ctx->video_surface, empty);
    wl_region_destroy(empty);

    apply_surface_geometry(ctx, ctx->logical_width, ctx->logical_height, scale_factor);

    ctx->subsurface = wl_subcompositor_get_subsurface(
        ctx->subcompositor, ctx->video_surface, ctx->parent_surface
    );
    if (!ctx->subsurface) {
        goto fail;
    }
    wl_subsurface_set_position(ctx->subsurface, 0, 0);
    wl_subsurface_place_below(ctx->subsurface, ctx->parent_surface);
    wl_subsurface_set_desync(ctx->subsurface);
    wl_surface_commit(ctx->video_surface);

    ctx->log = pl_log_create(PL_API_VER, pl_log_params(
        .log_cb = pl_log_color,
        .log_level = PL_LOG_WARN
    ));

    static const char *const INST_EXTS[] = {
        VK_KHR_SURFACE_EXTENSION_NAME,
        VK_KHR_WAYLAND_SURFACE_EXTENSION_NAME,
    };
    ctx->vk_inst = pl_vk_inst_create(ctx->log, pl_vk_inst_params(
        .extensions = INST_EXTS,
        .num_extensions = 2
    ));
    if (!ctx->vk_inst) {
        goto fail;
    }

    PFN_vkCreateWaylandSurfaceKHR create_wl_surface =
        (PFN_vkCreateWaylandSurfaceKHR)ctx->vk_inst->get_proc_addr(
            ctx->vk_inst->instance, "vkCreateWaylandSurfaceKHR"
        );
    if (!create_wl_surface) {
        goto fail;
    }
    VkWaylandSurfaceCreateInfoKHR surf_info = {
        .sType = VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
        .display = ctx->display,
        .surface = ctx->video_surface,
    };
    if (create_wl_surface(ctx->vk_inst->instance, &surf_info, NULL, &ctx->vk_surface) != VK_SUCCESS) {
        goto fail;
    }

    /* Prefer integrated GPU (matching GPUI compositor on hybrid laptops) unless overridden. */
    VkPhysicalDevice preferred_pd = VK_NULL_HANDLE;
    const char *gpu_pref = getenv("VEELA_GPU");
    bool want_discrete = gpu_pref && strcmp(gpu_pref, "discrete") == 0;
    PFN_vkEnumeratePhysicalDevices enum_pd =
        (PFN_vkEnumeratePhysicalDevices)ctx->vk_inst->get_proc_addr(
            ctx->vk_inst->instance, "vkEnumeratePhysicalDevices"
        );
    PFN_vkGetPhysicalDeviceProperties get_props =
        (PFN_vkGetPhysicalDeviceProperties)ctx->vk_inst->get_proc_addr(
            ctx->vk_inst->instance, "vkGetPhysicalDeviceProperties"
        );
    if (!want_discrete && enum_pd && get_props) {
        uint32_t pd_count = 0;
        if (enum_pd(ctx->vk_inst->instance, &pd_count, NULL) == VK_SUCCESS && pd_count > 0) {
            VkPhysicalDevice *pds = calloc(pd_count, sizeof(*pds));
            if (pds && enum_pd(ctx->vk_inst->instance, &pd_count, pds) == VK_SUCCESS) {
                for (uint32_t i = 0; i < pd_count; i++) {
                    VkPhysicalDeviceProperties props;
                    get_props(pds[i], &props);
                    if (props.deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU) {
                        preferred_pd = pds[i];
                        ctx->gpu_vendor_id = props.vendorID;
                        snprintf(ctx->gpu_name, sizeof(ctx->gpu_name), "%s", props.deviceName);
                        break;
                    }
                }
            }
            free(pds);
        }
    }

    ctx->vk = pl_vulkan_create(ctx->log, pl_vulkan_params(
        .instance = ctx->vk_inst->instance,
        .get_proc_addr = ctx->vk_inst->get_proc_addr,
        .surface = ctx->vk_surface,
        .device = preferred_pd,
        .allow_software = true,
        .async_transfer = true,
        .async_compute = true
    ));
    if (!ctx->vk) {
        goto fail;
    }
    if (ctx->gpu_name[0] == '\0' && get_props && ctx->vk->phys_device) {
        VkPhysicalDeviceProperties props;
        get_props(ctx->vk->phys_device, &props);
        ctx->gpu_vendor_id = props.vendorID;
        snprintf(ctx->gpu_name, sizeof(ctx->gpu_name), "%s", props.deviceName);
    }

    ctx->sw = pl_vulkan_create_swapchain(ctx->vk, pl_vulkan_swapchain_params(
        .surface = ctx->vk_surface,
        .present_mode = VK_PRESENT_MODE_FIFO_KHR,
        .swapchain_depth = 3,
        .disable_10bit_sdr = false
    ));
    if (!ctx->sw) {
        goto fail;
    }

    int w = ctx->phys_width;
    int h = ctx->phys_height;
    pl_swapchain_resize(ctx->sw, &w, &h);
    ctx->phys_width = w;
    ctx->phys_height = h;

    ctx->renderer = pl_renderer_create(ctx->log, ctx->vk->gpu);
    if (!ctx->renderer) {
        goto fail;
    }
    ctx->dp = pl_dispatch_create(ctx->log, ctx->vk->gpu);
    ctx->blur_enabled = 1;
    return ctx;

fail:
    if (ctx->renderer) {
        pl_renderer_destroy(&ctx->renderer);
    }
    if (ctx->sw) {
        pl_swapchain_destroy(&ctx->sw);
    }
    if (ctx->vk) {
        pl_vulkan_destroy(&ctx->vk);
    }
    if (ctx->vk_surface && ctx->vk_inst) {
        PFN_vkDestroySurfaceKHR destroy_surf =
            (PFN_vkDestroySurfaceKHR)ctx->vk_inst->get_proc_addr(
                ctx->vk_inst->instance, "vkDestroySurfaceKHR"
            );
        if (destroy_surf) {
            destroy_surf(ctx->vk_inst->instance, ctx->vk_surface, NULL);
        }
    }
    if (ctx->vk_inst) {
        pl_vk_inst_destroy(&ctx->vk_inst);
    }
    if (ctx->log) {
        pl_log_destroy(&ctx->log);
    }
    free(ctx->sub_parts_cached);
    free(ctx->sub_cpu_buf);
    destroy_wayland_objects(ctx);
    free(ctx);
    return NULL;
}

struct vl_sub_part {
    int32_t dst_x;
    int32_t dst_y;
    int32_t w;
    int32_t h;
    float color[4];
    const uint8_t *alpha;
};

static float mode_to_aspect(int mode) {
    switch (mode) {
        case 1: return 16.0f / 9.0f;
        case 2: return 4.0f / 3.0f;
        case 3: return 21.0f / 9.0f;
        case 4: return 16.0f / 10.0f;
        case 5: return 2.35f;
        default: return 0.0f;
    }
}

static void apply_video_geometry(
    const struct vl_placebo_ctx *ctx,
    struct pl_frame *image,
    struct pl_frame *target
) {
    float iw = pl_rect_w(image->crop);
    float ih = pl_rect_h(image->crop);
    if (iw <= 0.0f || ih <= 0.0f) {
        return;
    }

    /* 1. Crop source image centered to requested ratio (zooms in cleanly without distortion). */
    float crop_aspect = mode_to_aspect(ctx->crop_mode);
    if (ctx->crop_mode == 4) {
        crop_aspect = 1.0f;
    }
    if (crop_aspect > 0.0f) {
        pl_rect2df_aspect_set(&image->crop, crop_aspect, 0.0f);
    }

    /* 2. Rotation (0/90/180/270 deg) + H/V flip. */
    image->rotation = pl_rotation_normalize(ctx->rotation);
    if (ctx->flip_h) {
        float tmp = image->crop.x0;
        image->crop.x0 = image->crop.x1;
        image->crop.x1 = tmp;
    }
    if (ctx->flip_v) {
        float tmp = image->crop.y0;
        image->crop.y0 = image->crop.y1;
        image->crop.y1 = tmp;
    }

    /* 3. Aspect ratio / Fill / Zoom onto target viewport. */
    if (ctx->aspect_mode == 5) {
        /* Fill / stretch: keep full target.crop. */
    } else if (ctx->aspect_mode >= 1 && ctx->aspect_mode <= 4) {
        float forced = mode_to_aspect(ctx->aspect_mode);
        if (forced > 0.0f) {
            pl_rect2df_aspect_set(&target->crop, forced, 0.0f);
        }
    } else {
        float src_aspect = fabsf(pl_rect_w(image->crop)) / fmaxf(fabsf(pl_rect_h(image->crop)), 1.0f);
        src_aspect = pl_aspect_rotate(src_aspect, image->rotation);
        pl_rect2df_aspect_set(&target->crop, src_aspect, 0.0f);
    }

    float z = ctx->zoom_factor > 0.1f ? ctx->zoom_factor : 1.0f;
    if (fabsf(z - 1.0f) > 0.001f) {
        pl_rect2df_stretch(&target->crop, z, z);
    }
}

static bool rebuild_sub_overlay(
    struct vl_placebo_ctx *ctx,
    const struct vl_sub_part *parts_in,
    size_t count,
    float sub_dim
) {
    ctx->sub_parts_cached_valid = 0;
    if (!parts_in || count == 0) {
        return false;
    }

    pl_fmt r8 = pl_find_named_fmt(ctx->vk->gpu, "r8");
    if (!r8) {
        return false;
    }

    /* Compute simple shelf layout with 1px gutter to avoid linear-filter bleeding. */
    int atlas_w = 1024;
    int cur_x = 1, cur_y = 1, row_h = 0;
    for (size_t i = 0; i < count; i++) {
        int pw = parts_in[i].w;
        int ph = parts_in[i].h;
        if (pw <= 0 || ph <= 0 || !parts_in[i].alpha) {
            continue;
        }
        if (pw + 2 > atlas_w) {
            atlas_w = pw + 2;
        }
        if (cur_x + pw + 1 > atlas_w) {
            cur_x = 1;
            cur_y += row_h + 1;
            row_h = 0;
        }
        cur_x += pw + 1;
        if (ph > row_h) {
            row_h = ph;
        }
    }
    int atlas_h = cur_y + row_h + 2;
    if (atlas_h < 64) {
        atlas_h = 64;
    }

    int target_w = ctx->sub_atlas_w >= atlas_w ? ctx->sub_atlas_w : atlas_w;
    int target_h = ctx->sub_atlas_h >= atlas_h ? ctx->sub_atlas_h : atlas_h;
    if (!ctx->sub_atlas || target_w != ctx->sub_atlas_w || target_h != ctx->sub_atlas_h) {
        if (!pl_tex_recreate(ctx->vk->gpu, &ctx->sub_atlas, pl_tex_params(
                .w = target_w,
                .h = target_h,
                .format = r8,
                .sampleable = true,
                .host_writable = true
            ))) {
            return false;
        }
        ctx->sub_atlas_w = target_w;
        ctx->sub_atlas_h = target_h;
    }

    size_t needed_bytes = (size_t)target_w * (size_t)target_h;
    if (ctx->sub_cpu_cap < needed_bytes) {
        uint8_t *grown = realloc(ctx->sub_cpu_buf, needed_bytes);
        if (!grown) {
            return false;
        }
        ctx->sub_cpu_buf = grown;
        ctx->sub_cpu_cap = needed_bytes;
    }
    memset(ctx->sub_cpu_buf, 0, (size_t)target_w * (size_t)(atlas_h <= target_h ? atlas_h : target_h));

    struct pl_overlay_part *pl_parts = realloc(ctx->sub_parts_cached, count * sizeof(*pl_parts));
    if (!pl_parts) {
        return false;
    }
    ctx->sub_parts_cached = pl_parts;

    cur_x = 1;
    cur_y = 1;
    row_h = 0;
    int emitted = 0;
    float dim = (sub_dim > 0.0f && sub_dim <= 1.0f) ? sub_dim : 1.0f;

    for (size_t i = 0; i < count; i++) {
        int pw = parts_in[i].w;
        int ph = parts_in[i].h;
        if (pw <= 0 || ph <= 0 || !parts_in[i].alpha) {
            continue;
        }
        if (cur_x + pw + 1 > target_w) {
            cur_x = 1;
            cur_y += row_h + 1;
            row_h = 0;
        }
        if (cur_y + ph + 1 > target_h) {
            break;
        }
        for (int row = 0; row < ph; row++) {
            memcpy(
                ctx->sub_cpu_buf + (size_t)(cur_y + row) * (size_t)target_w + (size_t)cur_x,
                parts_in[i].alpha + (size_t)row * (size_t)pw,
                (size_t)pw
            );
        }
        struct pl_overlay_part *p = &pl_parts[emitted++];
        p->src = (pl_rect2df){
            .x0 = (float)cur_x,
            .y0 = (float)cur_y,
            .x1 = (float)(cur_x + pw),
            .y1 = (float)(cur_y + ph),
        };
        p->dst = (pl_rect2df){
            .x0 = (float)parts_in[i].dst_x,
            .y0 = (float)parts_in[i].dst_y,
            .x1 = (float)(parts_in[i].dst_x + pw),
            .y1 = (float)(parts_in[i].dst_y + ph),
        };
        p->color[0] = parts_in[i].color[0] * dim;
        p->color[1] = parts_in[i].color[1] * dim;
        p->color[2] = parts_in[i].color[2] * dim;
        p->color[3] = parts_in[i].color[3];

        cur_x += pw + 1;
        if (ph > row_h) {
            row_h = ph;
        }
    }

    if (emitted == 0) {
        return false;
    }

    bool uploaded = pl_tex_upload(ctx->vk->gpu, pl_tex_transfer_params(
        .tex = ctx->sub_atlas,
        .rc = { .x0 = 0, .y0 = 0, .x1 = target_w, .y1 = cur_y + row_h + 1 },
        .row_pitch = (size_t)target_w,
        .ptr = ctx->sub_cpu_buf
    ));
    if (!uploaded) {
        return false;
    }

    memset(&ctx->sub_overlay_cached, 0, sizeof(ctx->sub_overlay_cached));
    ctx->sub_overlay_cached.tex = ctx->sub_atlas;
    ctx->sub_overlay_cached.mode = PL_OVERLAY_MONOCHROME;
    ctx->sub_overlay_cached.coords = PL_OVERLAY_COORDS_DST_FRAME;
    ctx->sub_overlay_cached.repr = (struct pl_color_repr){
        .sys = PL_COLOR_SYSTEM_RGB,
        .levels = PL_COLOR_LEVELS_FULL,
        .alpha = PL_ALPHA_INDEPENDENT,
    };
    ctx->sub_overlay_cached.color = pl_color_space_srgb;
    ctx->sub_overlay_cached.parts = pl_parts;
    ctx->sub_overlay_cached.num_parts = emitted;
    ctx->sub_parts_cached_valid = 1;
    return true;
}

static bool ensure_scene_tex(struct vl_placebo_ctx *ctx, int full_w, int full_h, pl_fmt fmt) {
    if (ctx->scene_tex && ctx->scene_tex->params.w == full_w &&
        ctx->scene_tex->params.h == full_h && ctx->scene_tex->params.format == fmt) {
        return true;
    }
    struct pl_tex_params tp = {
        .w = full_w,
        .h = full_h,
        .format = fmt,
        .sampleable = true,
        .renderable = true,
        .blit_src = true,
        .blit_dst = true,
    };
    return pl_tex_recreate(ctx->vk->gpu, &ctx->scene_tex, &tp);
}

static bool ensure_blur_textures(struct vl_placebo_ctx *ctx, int full_w, int full_h, pl_fmt fmt) {
    int bw = full_w / 4;
    int bh = full_h / 4;
    if (bw < 16) bw = 16;
    if (bh < 16) bh = 16;
    if (ctx->blur_a && ctx->blur_b && ctx->blur_w == bw && ctx->blur_h == bh &&
        ctx->blur_a->params.format == fmt) {
        return true;
    }
    struct pl_tex_params tp = {
        .w = bw,
        .h = bh,
        .format = fmt,
        .sampleable = true,
        .renderable = true,
        .blit_dst = true,
    };
    if (!pl_tex_recreate(ctx->vk->gpu, &ctx->blur_a, &tp) ||
        !pl_tex_recreate(ctx->vk->gpu, &ctx->blur_b, &tp)) {
        return false;
    }
    ctx->blur_w = bw;
    ctx->blur_h = bh;
    ctx->blur_cache_valid = 0;
    return true;
}

static bool run_blur_pass(
    struct vl_placebo_ctx *ctx,
    pl_tex src,
    pl_tex dst,
    float step_x,
    float step_y
) {
    pl_shader sh = pl_dispatch_begin(ctx->dp);
    struct pl_desc_binding bind = { .object = src };
    struct pl_shader_desc desc = {
        .desc = {
            .name = "blur_src",
            .type = PL_DESC_SAMPLED_TEX,
        },
        .binding = bind,
    };
    float dir[2] = { step_x, step_y };
    struct pl_shader_var var_dir = {
        .var = {
            .name = "blur_dir",
            .type = PL_VAR_FLOAT,
            .dim_v = 2,
            .dim_m = 1,
            .dim_a = 1,
        },
        .data = dir,
    };
    float inv_sz[2] = { 1.0f / (float)dst->params.w, 1.0f / (float)dst->params.h };
    struct pl_shader_var var_inv = {
        .var = {
            .name = "blur_inv_sz",
            .type = PL_VAR_FLOAT,
            .dim_v = 2,
            .dim_m = 1,
            .dim_a = 1,
        },
        .data = inv_sz,
    };
    static const char *BODY =
        "vec2 uv = gl_FragCoord.xy * blur_inv_sz;\n"
        "vec2 d = blur_dir * blur_inv_sz;\n"
        "vec4 acc = texture(blur_src, uv) * 0.227027;\n"
        "acc += texture(blur_src, uv + d * 1.384615) * 0.316216;\n"
        "acc += texture(blur_src, uv - d * 1.384615) * 0.316216;\n"
        "acc += texture(blur_src, uv + d * 3.230769) * 0.070270;\n"
        "acc += texture(blur_src, uv - d * 3.230769) * 0.070270;\n"
        "color = vec4(acc.rgb, 1.0);\n";
    struct pl_custom_shader cs = {
        .description = "vl_acrylic_gaussian",
        .body = BODY,
        .input = PL_SHADER_SIG_NONE,
        .output = PL_SHADER_SIG_COLOR,
        .descriptors = &desc,
        .num_descriptors = 1,
        .variables = (struct pl_shader_var[]){ var_dir, var_inv },
        .num_variables = 2,
    };
    if (!pl_shader_custom(sh, &cs)) {
        pl_dispatch_abort(ctx->dp, &sh);
        return false;
    }
    return pl_dispatch_finish(ctx->dp, pl_dispatch_params(
        .shader = &sh,
        .target = dst
    ));
}

static void apply_acrylic_blur(struct vl_placebo_ctx *ctx, pl_tex src_tex, pl_tex dst_fbo) {
    if (!ctx->blur_enabled || ctx->blur_rect_count == 0 || !ctx->dp || !src_tex || !dst_fbo) {
        return;
    }
    if (!src_tex->params.blit_src || !dst_fbo->params.renderable || !dst_fbo->params.format ||
        !(dst_fbo->params.format->caps & PL_FMT_CAP_BLENDABLE)) {
        if (!ctx->blur_warned) {
            ctx->blur_warned = 1;
            fprintf(stderr,
                "veela: acrylic blur disabled (blit_src=%d renderable=%d blendable=%d)\n",
                src_tex->params.blit_src,
                dst_fbo->params.renderable,
                dst_fbo->params.format ? !!(dst_fbo->params.format->caps & PL_FMT_CAP_BLENDABLE) : 0);
        }
        return;
    }
    int fw = dst_fbo->params.w;
    int fh = dst_fbo->params.h;
    int sw = src_tex->params.w;
    int sh_h = src_tex->params.h;
    if (fw <= 0 || fh <= 0 || sw <= 0 || sh_h <= 0 ||
        !ensure_blur_textures(ctx, fw, fh, src_tex->params.format)) {
        return;
    }

    if (!ctx->blur_cache_valid) {
        pl_tex_blit(ctx->vk->gpu, pl_tex_blit_params(
            .src = src_tex,
            .dst = ctx->blur_a,
            .src_rc = { .x0 = 0, .y0 = 0, .z0 = 0, .x1 = sw, .y1 = sh_h, .z1 = 1 },
            .dst_rc = { .x0 = 0, .y0 = 0, .z0 = 0, .x1 = ctx->blur_w, .y1 = ctx->blur_h, .z1 = 1 },
            .sample_mode = PL_TEX_SAMPLE_LINEAR
        ));

        if (!run_blur_pass(ctx, ctx->blur_a, ctx->blur_b, 1.0f, 0.0f) ||
            !run_blur_pass(ctx, ctx->blur_b, ctx->blur_a, 0.0f, 1.0f) ||
            !run_blur_pass(ctx, ctx->blur_a, ctx->blur_b, 2.0f, 0.0f) ||
            !run_blur_pass(ctx, ctx->blur_b, ctx->blur_a, 0.0f, 2.0f) ||
            !run_blur_pass(ctx, ctx->blur_a, ctx->blur_b, 3.2f, 0.0f) ||
            !run_blur_pass(ctx, ctx->blur_b, ctx->blur_a, 0.0f, 3.2f)) {
            if (!ctx->blur_warned) {
                ctx->blur_warned = 1;
                fprintf(stderr, "veela: acrylic gaussian blur pass failed\n");
            }
            return;
        }
        ctx->blur_cache_valid = 1;
    }

    float inv_sz[2] = { 1.0f / (float)fw, 1.0f / (float)fh };
    for (size_t i = 0; i < ctx->blur_rect_count; i++) {
        struct vl_blur_rect r = ctx->blur_rects[i];
        if (r.w <= 1.0f || r.h <= 1.0f || r.alpha <= 0.01f) {
            continue;
        }
        int x0 = (int)floorf(r.x);
        int y0 = (int)floorf(r.y);
        int x1 = (int)ceilf(r.x + r.w);
        int y1 = (int)ceilf(r.y + r.h);
        if (x0 < 0) x0 = 0;
        if (y0 < 0) y0 = 0;
        if (x1 > fw) x1 = fw;
        if (y1 > fh) y1 = fh;
        if (x1 <= x0 || y1 <= y0) {
            continue;
        }

        float max_rad = 0.5f * (r.w < r.h ? r.w : r.h);
        float rad = r.radius < 0.0f ? 0.0f : (r.radius > max_rad ? max_rad : r.radius);
        float rect_v[4] = { r.x, r.y, r.w, r.h };
        float param_v[4] = { rad, r.alpha, inv_sz[0], inv_sz[1] };

        pl_shader sh = pl_dispatch_begin(ctx->dp);
        struct pl_shader_desc desc = {
            .desc = {
                .name = "blurred_tex",
                .type = PL_DESC_SAMPLED_TEX,
            },
            .binding = { .object = ctx->blur_a },
        };
        struct pl_shader_var vars[2] = {
            {
                .var = { .name = "u_rect", .type = PL_VAR_FLOAT, .dim_v = 4, .dim_m = 1, .dim_a = 1 },
                .data = rect_v,
            },
            {
                .var = { .name = "u_param", .type = PL_VAR_FLOAT, .dim_v = 4, .dim_m = 1, .dim_a = 1 },
                .data = param_v,
            },
        };
        static const char *COMP_BODY =
            "vec2 px = gl_FragCoord.xy;\n"
            "vec2 half_sz = u_rect.zw * 0.5;\n"
            "vec2 center = u_rect.xy + half_sz;\n"
            "float rad = u_param.x;\n"
            "vec2 q = abs(px - center) - half_sz + vec2(rad);\n"
            "float dist = length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - rad;\n"
            "float mask = smoothstep(0.8, -0.8, dist) * u_param.y;\n"
            "vec2 uv = px * u_param.zw;\n"
            "vec3 col = texture(blurred_tex, uv).rgb;\n"
            "color = vec4(col, mask);\n";
        struct pl_custom_shader cs = {
            .description = "vl_acrylic_round_composite",
            .body = COMP_BODY,
            .input = PL_SHADER_SIG_NONE,
            .output = PL_SHADER_SIG_COLOR,
            .descriptors = &desc,
            .num_descriptors = 1,
            .variables = vars,
            .num_variables = 2,
        };
        if (!pl_shader_custom(sh, &cs)) {
            pl_dispatch_abort(ctx->dp, &sh);
            continue;
        }
        pl_dispatch_finish(ctx->dp, pl_dispatch_params(
            .shader = &sh,
            .target = dst_fbo,
            .rect = { .x0 = x0, .y0 = y0, .x1 = x1, .y1 = y1 },
            .blend_params = &pl_alpha_overlay
        ));
    }
}

static int render_internal(
    struct vl_placebo_ctx *ctx,
    const AVFrame *av_frame,
    const struct vl_sub_part *subs,
    size_t sub_count,
    float sub_dim,
    int reuse_cached_subs
) {
    if (!ctx || !ctx->sw || !ctx->renderer) {
        return -1;
    }

    struct pl_swapchain_frame sw_frame;
    if (!pl_swapchain_start_frame(ctx->sw, &sw_frame)) {
        return -2;
    }

    struct pl_frame target;
    pl_frame_from_swapchain(&target, &sw_frame);

    static const float BLACK[4] = {0.0f, 0.0f, 0.0f, 1.0f};
    pl_tex_clear(ctx->vk->gpu, sw_frame.fbo, BLACK);

    if (reuse_cached_subs) {
        if (ctx->sub_parts_cached_valid) {
            target.overlays = &ctx->sub_overlay_cached;
            target.num_overlays = 1;
        }
    } else if (rebuild_sub_overlay(ctx, subs, sub_count, sub_dim)) {
        target.overlays = &ctx->sub_overlay_cached;
        target.num_overlays = 1;
    }

    bool want_blur = ctx->blur_enabled && ctx->blur_rect_count > 0 && ctx->dp && sw_frame.fbo;
    bool use_scene_tex = want_blur && !sw_frame.fbo->params.blit_src &&
        sw_frame.fbo->params.blit_dst && sw_frame.fbo->params.format &&
        ensure_scene_tex(ctx, sw_frame.fbo->params.w, sw_frame.fbo->params.h, sw_frame.fbo->params.format);
    if (use_scene_tex) {
        pl_tex_clear(ctx->vk->gpu, ctx->scene_tex, BLACK);
        target.planes[0].texture = ctx->scene_tex;
    }

    int ok = 1;
    if (av_frame && av_frame->width > 0 && av_frame->height > 0 && av_frame->format >= 0 &&
        av_pix_fmt_desc_get((enum AVPixelFormat)av_frame->format) != NULL) {
        struct pl_frame image;
        if (pl_map_avframe_ex(ctx->vk->gpu, &image, pl_avframe_params(
                .frame = av_frame,
                .tex = ctx->upload_tex,
                .map_dovi = true
            ))) {
            apply_video_geometry(ctx, &image, &target);
            struct pl_render_params params = pl_render_default_params;
            params.dynamic_constants = false;
            params.color_adjustment = &ctx->color_adj;
            if (ctx->num_user_hooks > 0) {
                params.hooks = ctx->user_hooks;
                params.num_hooks = ctx->num_user_hooks;
            }
            ok = pl_render_image(ctx->renderer, &image, &target, &params) ? 1 : 0;
            pl_unmap_avframe(ctx->vk->gpu, &image);
            if (use_scene_tex) {
                pl_tex_blit(ctx->vk->gpu, pl_tex_blit_params(
                    .src = ctx->scene_tex,
                    .dst = sw_frame.fbo,
                    .sample_mode = PL_TEX_SAMPLE_NEAREST
                ));
            }
            if (ok && want_blur) {
                apply_acrylic_blur(ctx, use_scene_tex ? ctx->scene_tex : sw_frame.fbo, sw_frame.fbo);
            }
        } else {
            ok = 0;
        }
    }

    if (!pl_swapchain_submit_frame(ctx->sw)) {
        return -3;
    }
    pl_swapchain_swap_buffers(ctx->sw);
    return ok ? 0 : -4;
}

int vl_placebo_has_viewporter(struct vl_placebo_ctx *ctx) {
    return (ctx && ctx->viewport) ? 1 : 0;
}

uint32_t vl_placebo_gpu_vendor_id(struct vl_placebo_ctx *ctx) {
    return ctx ? ctx->gpu_vendor_id : 0;
}

int vl_placebo_gpu_name(struct vl_placebo_ctx *ctx, char *out, size_t cap) {
    if (!ctx || !out || cap == 0) {
        return -1;
    }
    snprintf(out, cap, "%s", ctx->gpu_name);
    return 0;
}

int vl_placebo_render_avframe_subs_ex(
    struct vl_placebo_ctx *ctx,
    const AVFrame *av_frame,
    const struct vl_sub_part *subs,
    size_t sub_count,
    float sub_dim,
    int reuse_cached_subs
) {
    if (!ctx) {
        return -1;
    }
    if (av_frame) {
        ctx->blur_cache_valid = 0;
        if (!ctx->last_frame) {
            ctx->last_frame = av_frame_alloc();
        } else {
            av_frame_unref(ctx->last_frame);
        }
        if (ctx->last_frame && av_frame_ref(ctx->last_frame, av_frame) < 0) {
            av_frame_free(&ctx->last_frame);
        }
    }
    return render_internal(
        ctx,
        av_frame ? av_frame : ctx->last_frame,
        subs,
        sub_count,
        sub_dim,
        reuse_cached_subs
    );
}

int vl_placebo_render_avframe_subs(
    struct vl_placebo_ctx *ctx,
    const AVFrame *av_frame,
    const struct vl_sub_part *subs,
    size_t sub_count,
    float sub_dim
) {
    return vl_placebo_render_avframe_subs_ex(ctx, av_frame, subs, sub_count, sub_dim, 0);
}

int vl_placebo_render_avframe(struct vl_placebo_ctx *ctx, const AVFrame *av_frame) {
    return vl_placebo_render_avframe_subs_ex(ctx, av_frame, NULL, 0, 1.0f, 0);
}

int vl_placebo_clear(struct vl_placebo_ctx *ctx) {
    if (!ctx) {
        return -1;
    }
    if (ctx->last_frame) {
        av_frame_free(&ctx->last_frame);
    }
    ctx->sub_parts_cached_valid = 0;
    ctx->blur_cache_valid = 0;
    return render_internal(ctx, NULL, NULL, 0, 1.0f, 0);
}

int vl_placebo_resize(
    struct vl_placebo_ctx *ctx,
    int phys_width,
    int phys_height,
    int logical_width,
    int logical_height,
    float scale_factor
) {
    if (!ctx || !ctx->sw) {
        return -1;
    }
    apply_surface_geometry(ctx, logical_width, logical_height, scale_factor);

    int w = phys_width > 0 ? phys_width : 1;
    int h = phys_height > 0 ? phys_height : 1;
    if (!pl_swapchain_resize(ctx->sw, &w, &h)) {
        return -2;
    }
    ctx->phys_width = w;
    ctx->phys_height = h;
    ctx->sub_parts_cached_valid = 0;
    ctx->blur_cache_valid = 0;
    /* Re-render cached frame so paused, maximized, and fullscreen transitions snap immediately. */
    int rc = render_internal(ctx, ctx->last_frame, NULL, 0, 1.0f, 0);
    if (rc != 0 && ctx->video_surface) {
        wl_surface_commit(ctx->video_surface);
    }
    return rc;
}

void vl_placebo_set_geometry(
    struct vl_placebo_ctx *ctx,
    int aspect_mode,
    int crop_mode,
    int rotation,
    int flip_h,
    int flip_v,
    float zoom_factor
) {
    if (!ctx) {
        return;
    }
    ctx->aspect_mode = aspect_mode;
    ctx->crop_mode = crop_mode;
    ctx->rotation = rotation;
    ctx->flip_h = flip_h;
    ctx->flip_v = flip_v;
    ctx->zoom_factor = zoom_factor > 0.1f ? zoom_factor : 1.0f;
    ctx->blur_cache_valid = 0;
}

void vl_placebo_set_color_adj(
    struct vl_placebo_ctx *ctx,
    float brightness,
    float contrast,
    float saturation,
    float gamma,
    float hue
) {
    if (!ctx) {
        return;
    }
    ctx->color_adj.brightness = brightness;
    ctx->color_adj.contrast = contrast;
    ctx->color_adj.saturation = saturation;
    ctx->color_adj.gamma = gamma;
    ctx->color_adj.hue = hue;
    ctx->blur_cache_valid = 0;
}

void vl_placebo_set_blur(
    struct vl_placebo_ctx *ctx,
    int enabled,
    const struct vl_blur_rect *rects,
    size_t count
) {
    if (!ctx) {
        return;
    }
    ctx->blur_enabled = enabled ? 1 : 0;
    if (!rects || count == 0) {
        ctx->blur_rect_count = 0;
        return;
    }
    if (count > VL_MAX_BLUR_RECTS) {
        count = VL_MAX_BLUR_RECTS;
    }
    memcpy(ctx->blur_rects, rects, count * sizeof(*rects));
    ctx->blur_rect_count = count;
}

static void clear_user_hooks(struct vl_placebo_ctx *ctx) {
    for (int i = 0; i < ctx->num_user_hooks; i++) {
        if (ctx->user_hooks[i]) {
            pl_mpv_user_shader_destroy(&ctx->user_hooks[i]);
        }
    }
    ctx->num_user_hooks = 0;
}

int vl_placebo_load_shader(struct vl_placebo_ctx *ctx, const char *text, size_t len) {
    if (!ctx || !ctx->vk) {
        return -1;
    }
    clear_user_hooks(ctx);
    if (!text || len == 0) {
        ctx->blur_cache_valid = 0;
        return 0;
    }
    const struct pl_hook *hook = pl_mpv_user_shader_parse(ctx->vk->gpu, text, len);
    if (!hook) {
        return -2;
    }
    ctx->user_hooks[0] = hook;
    ctx->num_user_hooks = 1;
    ctx->blur_cache_valid = 0;
    return 0;
}

int vl_placebo_append_shader(struct vl_placebo_ctx *ctx, const char *text, size_t len) {
    if (!ctx || !ctx->vk) {
        return -1;
    }
    if (!text || len == 0) {
        return 0;
    }
    if (ctx->num_user_hooks >= 8) {
        return -3;
    }
    const struct pl_hook *hook = pl_mpv_user_shader_parse(ctx->vk->gpu, text, len);
    if (!hook) {
        return -2;
    }
    ctx->user_hooks[ctx->num_user_hooks++] = hook;
    ctx->blur_cache_valid = 0;
    return 0;
}

int vl_placebo_clear_shaders(struct vl_placebo_ctx *ctx) {
    if (!ctx) {
        return -1;
    }
    clear_user_hooks(ctx);
    ctx->blur_cache_valid = 0;
    return 0;
}

int vl_placebo_shader_param_count(struct vl_placebo_ctx *ctx, int shader_idx) {
    if (!ctx || shader_idx < 0 || shader_idx >= ctx->num_user_hooks) {
        return 0;
    }
    const struct pl_hook *h = ctx->user_hooks[shader_idx];
    return h ? h->num_parameters : 0;
}

int vl_placebo_get_shader_param_info(
    struct vl_placebo_ctx *ctx,
    int shader_idx,
    int param_idx,
    char *out_name,
    size_t name_cap,
    int *out_type,
    float *out_min,
    float *out_max,
    float *out_cur
) {
    if (!ctx || shader_idx < 0 || shader_idx >= ctx->num_user_hooks) {
        return -1;
    }
    const struct pl_hook *h = ctx->user_hooks[shader_idx];
    if (!h || param_idx < 0 || param_idx >= h->num_parameters) {
        return -1;
    }
    const struct pl_hook_par *p = &h->parameters[param_idx];
    if (out_name && name_cap > 0) {
        snprintf(out_name, name_cap, "%s", p->name ? p->name : "");
    }
    if (out_type) *out_type = (int)p->type;
    if (p->type == PL_VAR_FLOAT) {
        if (out_min) *out_min = p->minimum.f;
        if (out_max) *out_max = p->maximum.f;
        if (out_cur) *out_cur = p->data ? *(const float *)p->data : p->initial.f;
    } else if (p->type == PL_VAR_SINT) {
        if (out_min) *out_min = (float)p->minimum.i;
        if (out_max) *out_max = (float)p->maximum.i;
        if (out_cur) *out_cur = p->data ? (float)*(const int *)p->data : (float)p->initial.i;
    } else {
        if (out_min) *out_min = 0.0f;
        if (out_max) *out_max = 1.0f;
        if (out_cur) *out_cur = 0.0f;
    }
    return 0;
}

int vl_placebo_set_shader_param_f32(
    struct vl_placebo_ctx *ctx,
    int shader_idx,
    int param_idx,
    float value
) {
    if (!ctx || shader_idx < 0 || shader_idx >= ctx->num_user_hooks) {
        return -1;
    }
    const struct pl_hook *h = ctx->user_hooks[shader_idx];
    if (!h || param_idx < 0 || param_idx >= h->num_parameters) {
        return -1;
    }
    const struct pl_hook_par *p = &h->parameters[param_idx];
    if (p->type != PL_VAR_FLOAT) {
        return -3;
    }
    if (p->data) {
        float clamped = value;
        if (clamped < p->minimum.f) clamped = p->minimum.f;
        if (clamped > p->maximum.f) clamped = p->maximum.f;
        *(float *)p->data = clamped;
        ctx->blur_cache_valid = 0;
        return 0;
    }
    return -2;
}

void vl_placebo_destroy(struct vl_placebo_ctx *ctx) {
    if (!ctx) {
        return;
    }
    clear_user_hooks(ctx);
    if (ctx->last_frame) {
        av_frame_free(&ctx->last_frame);
    }
    if (ctx->vk) {
        pl_tex_destroy(ctx->vk->gpu, &ctx->scene_tex);
        pl_tex_destroy(ctx->vk->gpu, &ctx->blur_a);
        pl_tex_destroy(ctx->vk->gpu, &ctx->blur_b);
        pl_tex_destroy(ctx->vk->gpu, &ctx->sub_atlas);
        for (int i = 0; i < 4; i++) {
            pl_tex_destroy(ctx->vk->gpu, &ctx->upload_tex[i]);
        }
    }
    if (ctx->dp) {
        pl_dispatch_destroy(&ctx->dp);
    }
    if (ctx->renderer) {
        pl_renderer_destroy(&ctx->renderer);
    }
    if (ctx->sw) {
        pl_swapchain_destroy(&ctx->sw);
    }
    if (ctx->vk) {
        pl_vulkan_destroy(&ctx->vk);
    }
    if (ctx->vk_surface && ctx->vk_inst) {
        PFN_vkDestroySurfaceKHR destroy_surf =
            (PFN_vkDestroySurfaceKHR)ctx->vk_inst->get_proc_addr(
                ctx->vk_inst->instance, "vkDestroySurfaceKHR"
            );
        if (destroy_surf) {
            destroy_surf(ctx->vk_inst->instance, ctx->vk_surface, NULL);
        }
    }
    if (ctx->vk_inst) {
        pl_vk_inst_destroy(&ctx->vk_inst);
    }
    if (ctx->log) {
        pl_log_destroy(&ctx->log);
    }
    free(ctx->sub_parts_cached);
    free(ctx->sub_cpu_buf);
    destroy_wayland_objects(ctx);
    free(ctx);
}
