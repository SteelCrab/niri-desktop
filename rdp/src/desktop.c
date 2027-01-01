/* The niri side: pictures, cursor shape, keys and mouse. */
#include "niri-rdp.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <unistd.h>
#include <freerdp/codec/color.h>
#include <freerdp/input.h>
#include "ext-data-control-v1.h"
#include "ext-image-capture-source-v1.h"
#include "ext-image-copy-capture-v1.h"
#include "virtual-keyboard-unstable-v1.h"
#include "wlr-virtual-pointer-unstable-v1.h"

/* ---- what niri offers ------------------------------------------------------ */
static void out_geometry(void *d, struct wl_output *o, int32_t x, int32_t y, int32_t pw, int32_t ph, int32_t sp, const char *mk, const char *md, int32_t t) {}
static void out_mode(void *d, struct wl_output *o, uint32_t flags, int32_t w, int32_t h, int32_t r) { Sub *s = d; if (flags & WL_OUTPUT_MODE_CURRENT) { s->mode_w = w; s->mode_h = h; } }
static void out_done(void *d, struct wl_output *o) {}
static void out_scale(void *d, struct wl_output *o, int32_t f) {}
static void out_name(void *d, struct wl_output *o, const char *n) { Sub *s = d; snprintf(s->output_id, sizeof s->output_id, "%s", n); }
static void out_description(void *d, struct wl_output *o, const char *n) {}
static const struct wl_output_listener output_listener = { out_geometry, out_mode, out_done, out_scale, out_name, out_description };

static void reg_add(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t v)
{
	Sub *s = d;
#define BIND(field, type, version) else if (!strcmp(iface, type##_interface.name) && !s->field) s->field = wl_registry_bind(r, name, &type##_interface, v < version ? v : version)
	if (!strcmp(iface, wl_output_interface.name)) {
		if (s->output || v < 4) return;
		s->output = wl_registry_bind(r, name, &wl_output_interface, 4); s->output_name = name;
		wl_output_add_listener(s->output, &output_listener, s);
	}
	BIND(shm, wl_shm, 1);
	BIND(seat, wl_seat, 1);
	BIND(keyboards, zwp_virtual_keyboard_manager_v1, 1);
	BIND(pointers, zwlr_virtual_pointer_manager_v1, 2);
	BIND(sources, ext_output_image_capture_source_manager_v1, 1);
	BIND(copier, ext_image_copy_capture_manager_v1, 1);
	BIND(clipboards, ext_data_control_manager_v1, 1);
}
static void reg_del(void *d, struct wl_registry *r, uint32_t name)
{
	Sub *s = d;
	if (s->output && name == s->output_name) { LOG("the screen went away"); s->mode_w = s->mode_h = 0; }
}
static const struct wl_registry_listener registry_listener = { reg_add, reg_del };

static struct wl_buffer *new_buffer(Sub *s, uint32_t w, uint32_t h, uint32_t stride, uint32_t format, uint8_t **data)
{
	size_t size = (size_t)stride * h;
	int fd = memfd_create("niri-rdp", MFD_CLOEXEC);
	*data = MAP_FAILED;
	if (fd < 0 || !size || size > INT32_MAX || ftruncate(fd, size) < 0 || (*data = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0)) == MAP_FAILED) {
		LOG("no memory for a picture: %s", strerror(errno)); if (fd >= 0) close(fd); *data = NULL; return NULL;
	}
	struct wl_shm_pool *pool = wl_shm_create_pool(s->shm, fd, size);
	struct wl_buffer *b = wl_shm_pool_create_buffer(pool, 0, w, h, stride, format);
	wl_shm_pool_destroy(pool); close(fd);
	return b;
}

static UINT32 pixel_format(uint32_t f)
{
	switch (f) {
	case WL_SHM_FORMAT_XRGB8888: case WL_SHM_FORMAT_ARGB8888: return PIXEL_FORMAT_BGRX32;
	case WL_SHM_FORMAT_XBGR8888: case WL_SHM_FORMAT_ABGR8888: return PIXEL_FORMAT_RGBX32;
	default: return 0;
	}
}

/* ---- pictures ------------------------------------------------------------
 * A session remembers what it has handed out, and every request makes niri look again. So a change
 * that happens between two requests is not lost, as it would be with wlr-screencopy. */
static void pf_transform(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t t) {}
static void pf_damage(void *d, struct ext_image_copy_capture_frame_v1 *f, int32_t x, int32_t y, int32_t w, int32_t h)
{
	Sub *s = d;
	if (x < 0) { w += x; x = 0; }
	if (y < 0) { h += y; y = 0; }
	if (w <= 0 || h <= 0 || x >= (int32_t)s->w || y >= (int32_t)s->h) return;
	RECTANGLE_16 n = { x, y, w < (int32_t)s->w - x ? x + w : s->w, h < (int32_t)s->h - y ? y + h : s->h }, *l = &s->damage[31];
	if (s->n_damage < 32) { s->damage[s->n_damage++] = n; return; }
	if (n.left < l->left) l->left = n.left;
	if (n.top < l->top) l->top = n.top;
	if (n.right > l->right) l->right = n.right;
	if (n.bottom > l->bottom) l->bottom = n.bottom;
}
static void pf_time(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t a, uint32_t b, uint32_t c) {}
static void pf_ready(void *d, struct ext_image_copy_capture_frame_v1 *f) { ((Sub *)d)->state = 2; }
static void pf_failed(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t why) { ((Sub *)d)->state = 3; }
static const struct ext_image_copy_capture_frame_v1_listener frame_listener = { pf_transform, pf_damage, pf_time, pf_ready, pf_failed };

static void ps_size(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t w, uint32_t h) { Sub *s = d; s->want_w_px = w; s->want_h_px = h; }
static void ps_format(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t f) { Sub *s = d; if (pixel_format(f)) s->want_format = f; }
static void ps_device(void *d, struct ext_image_copy_capture_session_v1 *x, struct wl_array *a) {}
static void ps_dmabuf(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t f, struct wl_array *a) {}
static void ps_done(void *d, struct ext_image_copy_capture_session_v1 *x) { ((Sub *)d)->agreed = 1; }
static void ps_stopped(void *d, struct ext_image_copy_capture_session_v1 *x) { ((Sub *)d)->agreed = -1; }
static const struct ext_image_copy_capture_session_v1_listener picture_listener = { ps_size, ps_format, ps_device, ps_dmabuf, ps_done, ps_stopped };

/* Forget the running session. The next one begins with a whole picture. */
void desktop_drop_frame(Sub *s)
{
	if (s->frame) ext_image_copy_capture_frame_v1_destroy(s->frame);
	if (s->pictures) ext_image_copy_capture_session_v1_destroy(s->pictures);
	if (s->have_full || !s->blank_since) s->blank_since = ms();
	s->frame = NULL; s->pictures = NULL; s->state = s->agreed = 0; s->want_format = 0; s->have_full = 0;
}
static void drop_buffer(Sub *s)
{
	if (s->buffer) { wl_buffer_destroy(s->buffer); munmap(s->data, s->size); s->buffer = NULL; }
}
static int have_buffer(Sub *s)
{
	if (s->buffer && s->format == s->want_format && s->w == s->want_w_px && s->h == s->want_h_px) return 1;
	drop_buffer(s);
	if (!pixel_format(s->want_format) || !s->want_w_px || !s->want_h_px || s->want_w_px > 8192 || s->want_h_px > 8192) { LOG("this kind of picture is not supported"); return 0; }
	s->format = s->want_format; s->w = s->want_w_px; s->h = s->want_h_px; s->stride = s->w * 4;
	s->size = (size_t)s->stride * s->h; s->have_full = 0;
	return (s->buffer = new_buffer(s, s->w, s->h, s->stride, s->format, &s->data)) != NULL;
}

/* Pictures a second, for a client that gets them from the graphics card. waiting: how many it has not confirmed yet.
 * The library's own number falls to 10 as soon as there are two, which happens on every network with some delay. */
static UINT32 rate(UINT32 waiting) { return waiting < 3 ? 60 : waiting < 4 ? 30 : waiting < 5 ? 15 : 5; }

/* One step: ask for a picture when it is time, hand over a finished one. */
void desktop_capture(Sub *s)
{
	if (s->state >= 2) {
		int good = s->state == 2, n = 0;
		ext_image_copy_capture_frame_v1_destroy(s->frame); s->frame = NULL; s->state = 0;
		s->last_frame = ms();
		if (good && (s->common.server->surface->width != s->w || s->common.server->surface->height != s->h)) {
			good = set_size(s, s->w, s->h);
			s->have_full = 0;
		}
		if (!good) { desktop_drop_frame(s); s->last_frame += 100; return; } /* mostly a new size: begin again */
		RECTANGLE_16 all = { 0, 0, s->w, s->h };
		if (!s->have_full) n = put(s, s->data, pixel_format(s->format), s->stride, all, 0);
		else for (int i = 0; i < s->n_damage; i++) n += put(s, s->data, pixel_format(s->format), s->stride, s->damage[i], 0);
		s->have_full = 1;
		if (n) show(s);
	}
	if (s->agreed < 0) { desktop_drop_frame(s); s->last_frame = ms() + 200; }
	if (s->state || !s->mode_w) return;
	if (!s->pictures) {
		if ((int32_t)(ms() - s->last_frame) < 0) return;
		struct ext_image_capture_source_v1 *src = ext_output_image_capture_source_manager_v1_create_source(s->sources, s->output);
		s->pictures = ext_image_copy_capture_manager_v1_create_session(s->copier, src, 0);
		ext_image_copy_capture_session_v1_add_listener(s->pictures, &picture_listener, s);
		ext_image_capture_source_v1_destroy(src);
		s->agreed = 0;
	}
	if (!s->agreed) return;
	UINT32 fps = 30;
	ArrayList_Lock(s->common.server->clients);
	{ /* others may be there: somebody who has not logged in, or the one before */
		pthread_mutex_lock(&s->who); rdpShadowClient *c = s->holder; pthread_mutex_unlock(&s->who);
		if (c && ArrayList_Contains(s->common.server->clients, c) && c->encoder) fps = s->fast ? rate(shadow_encoder_inflight_frames(c->encoder)) : shadow_encoder_preferred_fps(c->encoder);
	}
	ArrayList_Unlock(s->common.server->clients);
	if (fps < 5) fps = 5;
	if ((int32_t)(ms() - s->last_frame) < (int32_t)(1000 / fps)) return;
	if (!have_buffer(s)) { desktop_drop_frame(s); s->last_frame = ms() + 1000; return; }
	s->state = 1; s->n_damage = 0;
	s->frame = ext_image_copy_capture_session_v1_create_frame(s->pictures);
	ext_image_copy_capture_frame_v1_add_listener(s->frame, &frame_listener, s);
	ext_image_copy_capture_frame_v1_attach_buffer(s->frame, s->buffer);
	ext_image_copy_capture_frame_v1_damage_buffer(s->frame, 0, 0, s->w, s->h);
	ext_image_copy_capture_frame_v1_capture(s->frame);
}

/* ---- cursor shape ----------------------------------------------------------- */
static void cursor_free(UINT32 id, SHADOW_MSG_OUT *m)
{
	SHADOW_MSG_OUT_POINTER_ALPHA_UPDATE *p = (SHADOW_MSG_OUT_POINTER_ALPHA_UPDATE *)m;
	free(p->xorMaskData); free(p->andMaskData); free(p);
}
void cursor_send(Sub *s)
{
	uint32_t w = s->cursor_bw, h = s->cursor_bh;
	if (!s->cursor_have || !w || !h || w > 96 || h > 96) return;
	/* The Mac app takes the rows of a picture to be padded to 4 bytes, but RDP pads them to 2. Both are the same
	 * if the width is a multiple of 32, for the colours as well as for the mask. The rest stays transparent. */
	uint32_t side = ((w > h ? w : h) + 31) / 32 * 32;
	uint8_t *square = calloc((size_t)side * side, 4);
	if (!square) return;
	for (uint32_t y = 0; y < h; y++) memcpy(square + (size_t)y * side * 4, s->cursor_last + (size_t)y * w * 4, (size_t)w * 4);
	SHADOW_MSG_OUT_POINTER_ALPHA_UPDATE *m = calloc(1, sizeof *m);
	if (!m) { free(square); return; }
	m->common.Free = cursor_free; m->width = side; m->height = side;
	m->xHot = s->cursor_x < 0 ? 0 : (uint32_t)s->cursor_x < w ? (uint32_t)s->cursor_x : w - 1;
	m->yHot = s->cursor_y < 0 ? 0 : (uint32_t)s->cursor_y < h ? (uint32_t)s->cursor_y : h - 1;
	int done = shadow_subsystem_pointer_convert_alpha_pointer_data_to_format(square, s->cursor_bformat == WL_SHM_FORMAT_ABGR8888 ? PIXEL_FORMAT_RGBA32 : PIXEL_FORMAT_BGRA32, TRUE, side, side, m);
	free(square);
	if (done < 0) { free(m); return; }
	post_to_holder(s, SHADOW_MSG_OUT_POINTER_ALPHA_UPDATE_ID, &m->common);
}
static void cf_transform(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t t) {}
static void cf_damage(void *d, struct ext_image_copy_capture_frame_v1 *f, int32_t x, int32_t y, int32_t w, int32_t h) {}
static void cf_time(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t a, uint32_t b, uint32_t c) {}
static void cf_ready(void *d, struct ext_image_copy_capture_frame_v1 *f)
{
	Sub *s = d;
	size_t size = (size_t)s->cursor_bw * s->cursor_bh * 4;
	ext_image_copy_capture_frame_v1_destroy(f); s->cursor_frame = NULL;
	if (s->cursor_have && !memcmp(s->cursor_last, s->cursor_data, size)) return;
	memcpy(s->cursor_last, s->cursor_data, size);
	s->cursor_have = 1;
	cursor_send(s);
}
static void cf_failed(void *d, struct ext_image_copy_capture_frame_v1 *f, uint32_t why) { Sub *s = d; ext_image_copy_capture_frame_v1_destroy(f); s->cursor_frame = NULL; }
static const struct ext_image_copy_capture_frame_v1_listener cursor_frame_listener = { cf_transform, cf_damage, cf_time, cf_ready, cf_failed };

static void cursor_drop_buffer(Sub *s)
{
	if (s->cursor_frame) { ext_image_copy_capture_frame_v1_destroy(s->cursor_frame); s->cursor_frame = NULL; }
	if (s->cursor_buffer) { wl_buffer_destroy(s->cursor_buffer); munmap(s->cursor_data, (size_t)s->cursor_bw * s->cursor_bh * 4); s->cursor_buffer = NULL; }
	free(s->cursor_last); s->cursor_last = NULL; s->cursor_have = 0; s->cursor_bw = s->cursor_bh = 0;
}
void cursor_tick(Sub *s)
{
	if (!s->cursor_session || s->cursor_frame || !s->cursor_w || !s->cursor_h) return;
	if (!s->cursor_buffer || s->cursor_bw != s->cursor_w || s->cursor_bh != s->cursor_h || s->cursor_bformat != s->cursor_format) {
		cursor_drop_buffer(s);
		if (s->cursor_w > 512 || s->cursor_h > 512) return;
		if (!(s->cursor_buffer = new_buffer(s, s->cursor_w, s->cursor_h, s->cursor_w * 4, s->cursor_format, &s->cursor_data))) return;
		s->cursor_bw = s->cursor_w; s->cursor_bh = s->cursor_h; s->cursor_bformat = s->cursor_format;
		if (!(s->cursor_last = calloc(s->cursor_w * s->cursor_h, 4))) { cursor_drop_buffer(s); return; }
	}
	s->cursor_frame = ext_image_copy_capture_session_v1_create_frame(s->cursor_session);
	ext_image_copy_capture_frame_v1_add_listener(s->cursor_frame, &cursor_frame_listener, s);
	ext_image_copy_capture_frame_v1_attach_buffer(s->cursor_frame, s->cursor_buffer);
	ext_image_copy_capture_frame_v1_damage_buffer(s->cursor_frame, 0, 0, s->cursor_bw, s->cursor_bh);
	ext_image_copy_capture_frame_v1_capture(s->cursor_frame);
}
static void cs_size(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t w, uint32_t h) { Sub *s = d; s->cursor_w = w; s->cursor_h = h; }
static void cs_format(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t f) { Sub *s = d; if (f == WL_SHM_FORMAT_ARGB8888 || (f == WL_SHM_FORMAT_ABGR8888 && s->cursor_format != WL_SHM_FORMAT_ARGB8888)) s->cursor_format = f; }
static void cs_device(void *d, struct ext_image_copy_capture_session_v1 *x, struct wl_array *a) {}
static void cs_dmabuf(void *d, struct ext_image_copy_capture_session_v1 *x, uint32_t f, struct wl_array *a) {}
static void cs_done(void *d, struct ext_image_copy_capture_session_v1 *x) {}
static void cs_stopped(void *d, struct ext_image_copy_capture_session_v1 *x) { ((Sub *)d)->cursor_w = 0; }
static const struct ext_image_copy_capture_session_v1_listener cursor_session_listener = { cs_size, cs_format, cs_device, cs_dmabuf, cs_done, cs_stopped };
static void cu_enter(void *d, struct ext_image_copy_capture_cursor_session_v1 *c) {}
static void cu_leave(void *d, struct ext_image_copy_capture_cursor_session_v1 *c) {}
static void cu_position(void *d, struct ext_image_copy_capture_cursor_session_v1 *c, int32_t x, int32_t y) {}
static void cu_hotspot(void *d, struct ext_image_copy_capture_cursor_session_v1 *c, int32_t x, int32_t y) { Sub *s = d; s->cursor_x = x; s->cursor_y = y; }
static const struct ext_image_copy_capture_cursor_session_v1_listener cursor_listener = { cu_enter, cu_leave, cu_position, cu_hotspot };

/* ---- connecting --------------------------------------------------------------- */
static void answered(void *d, struct wl_callback *c, uint32_t t) { *(int *)d = 1; }
static const struct wl_callback_listener answer_listener = { answered };
/* Like wl_display_roundtrip, but a niri that hangs does not hang us. */
static int roundtrip(Sub *s)
{
	int done = 0, bad = 0;
	struct wl_callback *c = wl_display_sync(s->display);
	wl_callback_add_listener(c, &answer_listener, &done);
	for (uint32_t end = ms() + 5000; !done && !bad;) bad = s->stop || (int32_t)(end - ms()) <= 0 || desktop_pump(s, 100) < 0;
	wl_callback_destroy(c);
	return done ? 0 : -1;
}
int desktop_connect(Sub *s)
{
	char path[256], name[64] = "", *dir = getenv("XDG_RUNTIME_DIR");
	if (s->display) return 1;
	snprintf(path, sizeof path, "%s/niri-desktop.ready", dir ? dir : "");
	FILE *f = fopen(path, "re"); /* written by niri itself, see native.kdl */
	if (!f) return 0;
	int got = fscanf(f, "%63s %255s", name, s->niri_socket);
	fclose(f);
	if (got != 2 || !(s->display = wl_display_connect(name))) return 0;
	s->registry = wl_display_get_registry(s->display);
	wl_registry_add_listener(s->registry, &registry_listener, s);
	if (roundtrip(s) < 0 || roundtrip(s) < 0
		|| !s->shm || !s->seat || !s->output || !s->mode_w || !s->output_id[0] || !s->copier || !s->sources || !s->keyboards || !s->pointers) { desktop_disconnect(s); return 0; }
	struct zwp_virtual_keyboard_v1 *k = zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(s->keyboards, s->seat);
	int fd = memfd_create("none", MFD_CLOEXEC); /* "no keymap": niri uses its own, as for a real keyboard */
	zwp_virtual_keyboard_v1_keymap(k, WL_KEYBOARD_KEYMAP_FORMAT_NO_KEYMAP, fd, 0);
	close(fd);
	pthread_mutex_lock(&s->input);
	memset(s->down, 0, sizeof s->down); s->buttons = 0;
	s->keyboard = k;
	s->pointer = zwlr_virtual_pointer_manager_v1_create_virtual_pointer_with_output(s->pointers, s->seat, s->output);
	pthread_mutex_unlock(&s->input);
	{
		struct ext_image_capture_source_v1 *src = ext_output_image_capture_source_manager_v1_create_source(s->sources, s->output);
		s->seat_pointer = wl_seat_get_pointer(s->seat);
		s->cursor = ext_image_copy_capture_manager_v1_create_pointer_cursor_session(s->copier, src, s->seat_pointer);
		ext_image_copy_capture_cursor_session_v1_add_listener(s->cursor, &cursor_listener, s);
		s->cursor_format = WL_SHM_FORMAT_ARGB8888;
		s->cursor_session = ext_image_copy_capture_cursor_session_v1_get_capture_session(s->cursor);
		ext_image_copy_capture_session_v1_add_listener(s->cursor_session, &cursor_session_listener, s);
		ext_image_capture_source_v1_destroy(src);
	}
	clip_niri_start(s);
	if (roundtrip(s) < 0) { LOG("niri refused us or does not answer"); desktop_disconnect(s); return 0; }
	LOG("connected to niri, screen %s %dx%d", s->output_id, s->mode_w, s->mode_h);
	return 1;
}

void desktop_disconnect(Sub *s)
{
	if (!s->display) return;
	pthread_mutex_lock(&s->input);
	s->keyboard = NULL; s->pointer = NULL;
	pthread_mutex_unlock(&s->input);
	clip_niri_stop(s);
	desktop_drop_frame(s);
	cursor_drop_buffer(s);
	drop_buffer(s);
	wl_display_disconnect(s->display); /* niri forgets everything that belonged to us */
	s->display = NULL; s->registry = NULL; s->shm = NULL; s->seat = NULL; s->seat_pointer = NULL; s->output = NULL;
	s->keyboards = NULL; s->pointers = NULL; s->sources = NULL; s->copier = NULL; s->clipboards = NULL; s->cursor = NULL; s->cursor_session = NULL;
	s->mode_w = s->mode_h = 0; s->output_id[0] = 0; s->cursor_w = s->cursor_h = 0;
}

int desktop_pump(Sub *s, int timeout)
{
	struct pollfd p[3] = { { s->wake, POLLIN, 0 }, { -1, POLLIN, 0 }, { -1, POLLIN, 0 } };
	if (s->display) {
		while (wl_display_prepare_read(s->display) != 0)
			if (wl_display_dispatch_pending(s->display) < 0) return -1;
		if (wl_display_flush(s->display) < 0 && errno != EAGAIN) { wl_display_cancel_read(s->display); return -1; }
		p[1].fd = wl_display_get_fd(s->display);
		p[2].fd = s->clip_pipe;
	}
	int n = poll(p, 3, timeout);
	if (n > 0 && p[0].revents) { uint64_t v; if (read(s->wake, &v, sizeof v) < 0) {} }
	if (!s->display) return 0;
	if (n > 0 && p[1].revents) { if (wl_display_read_events(s->display) < 0) return -1; }
	else wl_display_cancel_read(s->display);
	if (wl_display_dispatch_pending(s->display) < 0) return -1;
	if (n > 0 && p[2].revents) clip_pump(s);
	return 0;
}

/* ---- keys and mouse ------------------------------------------------------ */
static uint32_t evdev_code(UINT16 flags, UINT8 c)
{
	static const uint8_t ext[128] = {
		[0x10] = KEY_PREVIOUSSONG, [0x19] = KEY_NEXTSONG, [0x1C] = KEY_KPENTER, [0x1D] = KEY_RIGHTCTRL, [0x20] = KEY_MUTE, [0x22] = KEY_PLAYPAUSE,
		[0x24] = KEY_STOPCD, [0x2E] = KEY_VOLUMEDOWN, [0x30] = KEY_VOLUMEUP, [0x35] = KEY_KPSLASH, [0x37] = KEY_SYSRQ, [0x38] = KEY_RIGHTALT,
		[0x46] = KEY_PAUSE, [0x47] = KEY_HOME, [0x48] = KEY_UP, [0x49] = KEY_PAGEUP, [0x4B] = KEY_LEFT, [0x4D] = KEY_RIGHT, [0x4F] = KEY_END,
		[0x50] = KEY_DOWN, [0x51] = KEY_PAGEDOWN, [0x52] = KEY_INSERT, [0x53] = KEY_DELETE, [0x5B] = KEY_LEFTMETA, [0x5C] = KEY_RIGHTMETA, [0x5D] = KEY_COMPOSE,
	};
	if (flags & KBD_FLAGS_EXTENDED1) return c == 0x1D ? KEY_PAUSE : 0;
	if (flags & KBD_FLAGS_EXTENDED) return c < 128 ? ext[c] : 0;
	switch (c) {
	case 0x70: return KEY_KATAKANAHIRAGANA;
	case 0x71: case 0xF1: return KEY_HANJA;
	case 0x72: case 0xF2: return KEY_HANGEUL;
	case 0x73: return KEY_RO;
	case 0x79: return KEY_HENKAN;
	case 0x7B: return KEY_MUHENKAN;
	case 0x7D: return KEY_YEN;
	case 0x7E: return KEY_KPCOMMA;
	default: return c <= KEY_F12 ? c : c >= 0x64 && c <= 0x6E ? KEY_F13 + (c - 0x64) : 0;
	}
}

/* s->input must be held, and s->keyboard set */
static void key(Sub *s, uint32_t code, int on)
{
	int was = s->down[code / 8] >> (code % 8) & 1;
	if (!code || was == on) return; /* the client repeats held keys, but the apps do that themselves */
	s->down[code / 8] ^= 1 << (code % 8);
	if (on) s->touched = ms();
	zwp_virtual_keyboard_v1_key(s->keyboard, ms(), code, on);
}
static const uint32_t button_codes[5] = { BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA };
static void button(Sub *s, int n, int on)
{
	if ((s->buttons >> n & 1) == on) return;
	s->buttons ^= 1 << n;
	if (on) s->touched = ms();
	zwlr_virtual_pointer_v1_button(s->pointer, ms(), button_codes[n], on);
}
void release_all(Sub *s)
{
	pthread_mutex_lock(&s->input);
	if (s->keyboard) {
		for (uint32_t c = 1; c < KEY_CNT; c++) key(s, c, 0);
		int held = s->buttons;
		for (int n = 0; n < 5; n++) button(s, n, 0);
		if (held) zwlr_virtual_pointer_v1_frame(s->pointer);
		wl_display_flush(s->display);
	}
	pthread_mutex_unlock(&s->input);
}

/* Returns 1 with s->input held when this client may type into niri now. */
static int begin(Sub *s, rdpShadowClient *c)
{
	if (!is_holder(s, c) || s->phase != RUNNING) return 0;
	pthread_mutex_lock(&s->input);
	if (s->keyboard) return 1;
	pthread_mutex_unlock(&s->input);
	return 0;
}
static void end(Sub *s) { wl_display_flush(s->display); pthread_mutex_unlock(&s->input); }

BOOL on_sync(rdpShadowSubsystem *sub, rdpShadowClient *c, UINT32 flags) { Sub *s = (Sub *)sub; if (is_holder(s, c)) release_all(s); return TRUE; }
BOOL on_key(rdpShadowSubsystem *sub, rdpShadowClient *c, UINT16 flags, UINT8 code)
{
	Sub *s = (Sub *)sub;
	uint32_t k = evdev_code(flags, code);
	if (begin(s, c)) { key(s, k, !(flags & KBD_FLAGS_RELEASE)); end(s); }
	else if (is_holder(s, c) && !(flags & KBD_FLAGS_RELEASE) && s->yes.w && (k == KEY_ENTER || k == KEY_KPENTER || k == KEY_ESC)) {
		int held = ms() - s->key_at < 700; /* a key that is held down repeats: it was not meant for this screen */
		s->key_at = ms();
		/* Where "yes" closes windows, only the mouse can say it. */
		int answer = k == KEY_ESC || s->phase == HUNG ? 2 : s->phase == ASK_GNOME ? 0 : 1;
		if (!held && answer && ms() - s->shown_at > 1000) { s->clicked = answer; poke(s); }
	}
	return TRUE;
}
/* We tell clients not to send finished characters (see on_capabilities). If one does it anyway,
 * press the keys of a US keyboard that make the character. */
BOOL on_unicode(rdpShadowSubsystem *sub, rdpShadowClient *c, UINT16 flags, UINT16 code)
{
	static const char plain[] = "\0\0331234567890-=\b\tqwertyuiop[]\n\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
	static const char shift[] = "\0\0!@#$%^&*()_+\0\0QWERTYUIOP{}\0\0ASDFGHJKL:\"~\0|ZXCVBNM<>?";
	Sub *s = (Sub *)sub;
	static int told;
	if (!told++) LOG("the client sends characters instead of keys");
	if ((flags & KBD_FLAGS_RELEASE) || !code || code > 126) return TRUE;
	if (code == '\r') code = '\n';
	const char *p = memchr(plain + 1, code, sizeof plain - 2), *q = p ? NULL : memchr(shift + 2, code, sizeof shift - 3);
	uint32_t k = p ? p - plain : q ? q - shift : 0;
	if (!k || !begin(s, c)) return TRUE;
	if (q) key(s, KEY_LEFTSHIFT, 1);
	key(s, k, 1); key(s, k, 0);
	if (q) key(s, KEY_LEFTSHIFT, 0);
	end(s);
	return TRUE;
}
static void move(Sub *s, UINT16 x, UINT16 y)
{
	rdpShadowSurface *f = s->common.server->surface;
	uint32_t w = f->width, h = f->height;
	if (x < w && y < h) zwlr_virtual_pointer_v1_motion_absolute(s->pointer, ms(), x, y, w, h);
}
BOOL on_mouse(rdpShadowSubsystem *sub, rdpShadowClient *c, UINT16 flags, UINT16 x, UINT16 y)
{
	Sub *s = (Sub *)sub;
	if (!begin(s, c)) {
		if (is_holder(s, c) && s->yes.w && (flags & PTR_FLAGS_BUTTON1) && !(flags & PTR_FLAGS_DOWN) && !(flags & (PTR_FLAGS_WHEEL | PTR_FLAGS_HWHEEL))) {
#define IN(b) (x >= (b).x && x < (b).x + (b).w && y >= (b).y && y < (b).y + (b).h)
			if (IN(s->yes)) { s->clicked = 1; poke(s); }
			else if (IN(s->no)) { s->clicked = 2; poke(s); }
		}
		return TRUE;
	}
	if (flags & (PTR_FLAGS_WHEEL | PTR_FLAGS_HWHEEL)) {
		int n = flags & WheelRotationMask; /* 9-bit two's complement, 120 is one notch */
		if (n & PTR_FLAGS_WHEEL_NEGATIVE) n -= 0x200;
		int horizontal = !!(flags & PTR_FLAGS_HWHEEL), down = horizontal ? n : -n;
		uint32_t axis = horizontal ? WL_POINTER_AXIS_HORIZONTAL_SCROLL : WL_POINTER_AXIS_VERTICAL_SCROLL;
		wl_fixed_t v = wl_fixed_from_double(down * 15.0 / 120.0);
		int notch = n % 120 == 0;
		zwlr_virtual_pointer_v1_axis_source(s->pointer, notch ? WL_POINTER_AXIS_SOURCE_WHEEL : WL_POINTER_AXIS_SOURCE_CONTINUOUS);
		if (notch) zwlr_virtual_pointer_v1_axis_discrete(s->pointer, ms(), axis, v, down / 120);
		else zwlr_virtual_pointer_v1_axis(s->pointer, ms(), axis, v);
	} else {
		move(s, x, y);
		int b = flags & PTR_FLAGS_BUTTON1 ? 0 : flags & PTR_FLAGS_BUTTON2 ? 1 : flags & PTR_FLAGS_BUTTON3 ? 2 : -1;
		if (b >= 0) button(s, b, !!(flags & PTR_FLAGS_DOWN));
	}
	zwlr_virtual_pointer_v1_frame(s->pointer);
	end(s);
	return TRUE;
}
BOOL on_mouse_ext(rdpShadowSubsystem *sub, rdpShadowClient *c, UINT16 flags, UINT16 x, UINT16 y)
{
	Sub *s = (Sub *)sub;
	if (!begin(s, c)) return TRUE;
	move(s, x, y);
	int b = flags & PTR_XFLAGS_BUTTON1 ? 3 : flags & PTR_XFLAGS_BUTTON2 ? 4 : -1;
	if (b >= 0) button(s, b, !!(flags & PTR_XFLAGS_DOWN));
	zwlr_virtual_pointer_v1_frame(s->pointer);
	end(s);
	return TRUE;
}
