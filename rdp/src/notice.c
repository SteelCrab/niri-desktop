/* The few screens that are not the desktop: a question, "please wait", an error. */
#include "niri-rdp.h"
#include <math.h>
#include <string.h>
#include <cairo.h>
#include <pango/pangocairo.h>
#include <freerdp/codec/color.h>

static void round_rect(cairo_t *c, double x, double y, double w, double h, double r)
{
	cairo_new_sub_path(c);
	cairo_arc(c, x + w - r, y + r, r, -M_PI / 2, 0); cairo_arc(c, x + w - r, y + h - r, r, 0, M_PI / 2);
	cairo_arc(c, x + r, y + h - r, r, M_PI / 2, M_PI); cairo_arc(c, x + r, y + r, r, M_PI, 3 * M_PI / 2);
	cairo_close_path(c);
}

/* returns the height; draws only when "draw" is set */
static int text(cairo_t *c, const char *t, const char *font, double x, double y, double w, int middle, int draw)
{
	PangoLayout *l = pango_cairo_create_layout(c);
	PangoFontDescription *f = pango_font_description_from_string(font);
	int h;
	pango_layout_set_font_description(l, f);
	pango_layout_set_width(l, w * PANGO_SCALE);
	pango_layout_set_wrap(l, PANGO_WRAP_WORD_CHAR);
	pango_layout_set_line_spacing(l, 1.35);
	pango_layout_set_alignment(l, middle ? PANGO_ALIGN_CENTER : PANGO_ALIGN_LEFT);
	pango_layout_set_text(l, t, -1);
	pango_layout_get_pixel_size(l, NULL, &h);
	if (draw) { cairo_move_to(c, x, y); pango_cairo_show_layout(c, l); }
	pango_font_description_free(f); g_object_unref(l);
	return h;
}

void notice(Sub *s, enum phase kind)
{
	static const struct { const char *title, *body, *yes, *no; } say[] = {
		[IDLE] = { "", "", NULL, NULL },
		[RUNNING] = { "", "", NULL, NULL },
		[ASK_GNOME] = { "그놈이 켜져 있습니다", "끝내면 그놈에 열어 둔 창이 모두 닫힙니다.", "그놈 끝내고 열기", "취소" },
		[STOPPING_GNOME] = { "그놈을 끝내는 중", "", NULL, NULL },
		[STARTING] = { "여는 중", "", NULL, NULL },
		[FAILED] = { "niri가 열리지 않았습니다", "안 되면 예전 연결로 들어가세요.", "다시 시도", "끊기" },
		[CRASHED] = { "niri가 갑자기 꺼졌습니다", "열어 둔 창도 닫혔습니다.", "다시 열기", "끊기" },
		[BUSY] = { "노트북을 다른 사람이 쓰고 있습니다", "열면 그 사람의 화면이 가려집니다. 작업은 남습니다.", "그래도 열기", "끊기" },
		[HUNG] = { "niri가 대답하지 않습니다", "다시 켜면 열어 둔 창이 모두 닫힙니다.", "다시 켜기", "기다리기" },
	};
	uint32_t W = s->common.server->surface->width, H = s->common.server->surface->height;
	cairo_surface_t *f = cairo_image_surface_create(CAIRO_FORMAT_RGB24, W, H);
	cairo_t *c = cairo_create(f);
	double z = s->want_scale > 100 ? s->want_scale / 100.0 : 1, vw = W / z, vh = H / z;
	s->yes.w = s->no.w = 0;
	cairo_scale(c, z, z);
	cairo_set_source_rgb(c, 0x10 / 255., 0x15 / 255., 0x21 / 255.); cairo_paint(c);
	if (*say[kind].title) {
		double w = vw < 640 ? vw - 32 : 560, pad = 32, in = w - 2 * pad, x = (vw - w) / 2;
		int th = text(c, say[kind].title, "Sans Bold 16", 0, 0, in, 0, 0), bh = *say[kind].body ? text(c, say[kind].body, "Sans 11", 0, 0, in, 0, 0) : 0;
		double h = 2 * pad + th + (bh ? 12 + bh : 0) + (say[kind].yes ? 28 + 44 : 0), y = (vh - h) / 2;
		round_rect(c, x, y, w, h, 16);
		cairo_set_source_rgb(c, 0x1c / 255., 0x24 / 255., 0x36 / 255.); cairo_fill(c);
		cairo_set_source_rgb(c, 0xf2 / 255., 0xf5 / 255., 0xfb / 255.);
		text(c, say[kind].title, "Sans Bold 16", x + pad, y + pad, in, 0, 1);
		cairo_set_source_rgb(c, 0xb4 / 255., 0xbf / 255., 0xd4 / 255.);
		if (bh) text(c, say[kind].body, "Sans 11", x + pad, y + pad + th + 12, in, 0, 1);
		if (say[kind].yes) {
			double by = y + h - pad - 44, yw = 220, nw = 120, yx = x + w - pad - yw, nx = yx - 12 - nw;
			round_rect(c, yx, by, yw, 44, 10); cairo_set_source_rgb(c, 0x7f / 255., 0xc8 / 255., 1); cairo_fill(c);
			round_rect(c, nx, by, nw, 44, 10); cairo_set_source_rgb(c, 0x2c / 255., 0x37 / 255., 0x50 / 255.); cairo_fill(c);
			int t = text(c, say[kind].yes, "Sans Bold 11", 0, 0, yw, 1, 0);
			cairo_set_source_rgb(c, 0x0b / 255., 0x1a / 255., 0x2b / 255.); text(c, say[kind].yes, "Sans Bold 11", yx, by + (44 - t) / 2., yw, 1, 1);
			cairo_set_source_rgb(c, 0xf2 / 255., 0xf5 / 255., 0xfb / 255.); text(c, say[kind].no, "Sans 11", nx, by + (44 - t) / 2., nw, 1, 1);
			s->yes.x = yx * z; s->yes.y = by * z; s->yes.w = yw * z; s->yes.h = 44 * z;
			s->no.x = nx * z; s->no.y = by * z; s->no.w = nw * z; s->no.h = 44 * z;
		}
	}
	cairo_destroy(c);
	cairo_surface_flush(f);
	RECTANGLE_16 all = { 0, 0, W, H };
	put(s, cairo_image_surface_get_data(f), PIXEL_FORMAT_BGRX32, cairo_image_surface_get_stride(f), all, 0);
	cairo_surface_destroy(f);
	s->clicked = 0;
	s->shown_at = ms();
	show(s);
}
