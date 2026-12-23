#include <ass/ass.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

struct vl_ass_ctx {
    ASS_Library *library;
    ASS_Renderer *renderer;
    ASS_Track *primary;
    ASS_Track *secondary;
    int width;
    int height;
    int fonts_initialized;
};

struct vl_ass_bitmap {
    int32_t dst_x;
    int32_t dst_y;
    int32_t w;
    int32_t h;
    int32_t stride;
    float color[4]; /* straight RGBA normalized 0..1 */
    const uint8_t *bitmap;
};

static void quiet_msg_cb(int level, const char *fmt, va_list va, void *data) {
    (void)level;
    (void)fmt;
    (void)va;
    (void)data;
}

struct vl_ass_ctx *vl_ass_create(int width, int height) {
    struct vl_ass_ctx *ctx = calloc(1, sizeof(*ctx));
    if (!ctx) {
        return NULL;
    }
    ctx->library = ass_library_init();
    if (!ctx->library) {
        free(ctx);
        return NULL;
    }
    ass_set_message_cb(ctx->library, quiet_msg_cb, NULL);
    ass_set_extract_fonts(ctx->library, 1);

    ctx->renderer = ass_renderer_init(ctx->library);
    if (!ctx->renderer) {
        ass_library_done(ctx->library);
        free(ctx);
        return NULL;
    }
    ctx->width = width > 0 ? width : 1280;
    ctx->height = height > 0 ? height : 720;
    ass_set_frame_size(ctx->renderer, ctx->width, ctx->height);
    ass_set_storage_size(ctx->renderer, ctx->width, ctx->height);
    ass_set_hinting(ctx->renderer, ASS_HINTING_NORMAL);
    /* Lazy fontconfig init deferred until a track is actually loaded so startup stays <80ms. */
    return ctx;
}

static void ensure_fonts(struct vl_ass_ctx *ctx) {
    if (!ctx->fonts_initialized) {
        ass_set_fonts(
            ctx->renderer,
            NULL,
            "Sans",
            ASS_FONTPROVIDER_AUTODETECT,
            NULL,
            1
        );
        ctx->fonts_initialized = 1;
    }
}

void vl_ass_set_frame_size(struct vl_ass_ctx *ctx, int width, int height) {
    if (!ctx || !ctx->renderer) {
        return;
    }
    int w = width > 0 ? width : 1;
    int h = height > 0 ? height : 1;
    if (w == ctx->width && h == ctx->height) {
        return;
    }
    ctx->width = w;
    ctx->height = h;
    ass_set_frame_size(ctx->renderer, w, h);
    ass_set_storage_size(ctx->renderer, w, h);
}

int vl_ass_load_memory(struct vl_ass_ctx *ctx, int secondary, const char *data, size_t len) {
    if (!ctx || !ctx->library) {
        return -1;
    }
    ASS_Track **slot = secondary ? &ctx->secondary : &ctx->primary;
    if (*slot) {
        ass_free_track(*slot);
        *slot = NULL;
    }
    if (!data || len == 0) {
        return 0;
    }
    ensure_fonts(ctx);
    *slot = ass_read_memory(ctx->library, (char *)data, len, "UTF-8");
    return *slot ? 0 : -2;
}

/* Initializes an empty streaming ASS track fed incrementally via ass_process_chunk (zero full-file scan). */
int vl_ass_init_stream(struct vl_ass_ctx *ctx, int secondary, const char *codec_private, size_t len) {
    if (!ctx || !ctx->library) {
        return -1;
    }
    ASS_Track **slot = secondary ? &ctx->secondary : &ctx->primary;
    if (*slot) {
        ass_free_track(*slot);
        *slot = NULL;
    }
    ensure_fonts(ctx);
    ASS_Track *track = ass_new_track(ctx->library);
    if (!track) {
        return -2;
    }
    if (codec_private && len > 0) {
        ass_process_codec_private(track, codec_private, (int)len);
    }
    *slot = track;
    return 0;
}

void vl_ass_process_chunk(
    struct vl_ass_ctx *ctx,
    int secondary,
    const char *data,
    size_t len,
    int64_t timecode_ms,
    int64_t duration_ms
) {
    if (!ctx || !data || len == 0) {
        return;
    }
    ASS_Track *track = secondary ? ctx->secondary : ctx->primary;
    if (!track) {
        return;
    }
    ass_process_chunk(track, data, (int)len, (long long)timecode_ms, (long long)duration_ms);
}

void vl_ass_flush_events(struct vl_ass_ctx *ctx, int secondary) {
    if (!ctx) {
        return;
    }
    ASS_Track *track = secondary ? ctx->secondary : ctx->primary;
    if (track) {
        ass_flush_events(track);
    }
}

void vl_ass_set_font_scale(struct vl_ass_ctx *ctx, double scale) {
    if (!ctx || !ctx->renderer) {
        return;
    }
    if (scale < 0.25) {
        scale = 0.25;
    } else if (scale > 4.0) {
        scale = 4.0;
    }
    ass_set_font_scale(ctx->renderer, scale);
}

void vl_ass_clear_track(struct vl_ass_ctx *ctx, int secondary) {
    if (!ctx) {
        return;
    }
    ASS_Track **slot = secondary ? &ctx->secondary : &ctx->primary;
    if (*slot) {
        ass_free_track(*slot);
        *slot = NULL;
    }
}

typedef void (*vl_ass_emit_cb)(const struct vl_ass_bitmap *items, size_t count, int changed, void *user_data);

static void emit_track_images(ASS_Image *img, struct vl_ass_bitmap *buf, size_t *out_count, size_t cap) {
    for (ASS_Image *cur = img; cur != NULL && *out_count < cap; cur = cur->next) {
        if (cur->w <= 0 || cur->h <= 0 || !cur->bitmap) {
            continue;
        }
        uint32_t c = cur->color;
        float r = (float)((c >> 24) & 0xFF) / 255.0f;
        float g = (float)((c >> 16) & 0xFF) / 255.0f;
        float b = (float)((c >> 8) & 0xFF) / 255.0f;
        float a = (float)(255 - (c & 0xFF)) / 255.0f;
        if (a <= 0.0f) {
            continue;
        }
        struct vl_ass_bitmap *item = &buf[*out_count];
        item->dst_x = cur->dst_x;
        item->dst_y = cur->dst_y;
        item->w = cur->w;
        item->h = cur->h;
        item->stride = cur->stride;
        item->color[0] = r;
        item->color[1] = g;
        item->color[2] = b;
        item->color[3] = a;
        item->bitmap = cur->bitmap;
        (*out_count)++;
    }
}

int vl_ass_render(
    struct vl_ass_ctx *ctx,
    int64_t primary_ms,
    int64_t secondary_ms,
    vl_ass_emit_cb cb,
    void *user_data
) {
    if (!ctx || !ctx->renderer || !cb) {
        return -1;
    }
    if (!ctx->primary && !ctx->secondary) {
        cb(NULL, 0, 0, user_data);
        return 0;
    }
    ensure_fonts(ctx);

    int changed_total = 0;
    ASS_Image *img1 = NULL;
    ASS_Image *img2 = NULL;
    if (ctx->primary) {
        int ch = 0;
        img1 = ass_render_frame(ctx->renderer, ctx->primary, primary_ms, &ch);
        changed_total |= ch;
    }
    if (ctx->secondary) {
        int ch = 0;
        img2 = ass_render_frame(ctx->renderer, ctx->secondary, secondary_ms, &ch);
        changed_total |= ch;
    }

    size_t count = 0;
    for (ASS_Image *cur = img1; cur != NULL; cur = cur->next) {
        count++;
    }
    for (ASS_Image *cur = img2; cur != NULL; cur = cur->next) {
        count++;
    }
    if (count == 0) {
        cb(NULL, 0, changed_total, user_data);
        return 0;
    }

    struct vl_ass_bitmap *buf = malloc(count * sizeof(*buf));
    if (!buf) {
        return -2;
    }
    size_t emitted = 0;
    emit_track_images(img1, buf, &emitted, count);
    emit_track_images(img2, buf, &emitted, count);
    cb(buf, emitted, changed_total, user_data);
    free(buf);
    return 0;
}

void vl_ass_destroy(struct vl_ass_ctx *ctx) {
    if (!ctx) {
        return;
    }
    if (ctx->primary) {
        ass_free_track(ctx->primary);
    }
    if (ctx->secondary) {
        ass_free_track(ctx->secondary);
    }
    if (ctx->renderer) {
        ass_renderer_done(ctx->renderer);
    }
    if (ctx->library) {
        ass_library_done(ctx->library);
    }
    free(ctx);
}
