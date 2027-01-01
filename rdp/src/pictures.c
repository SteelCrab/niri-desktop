/* How pictures go out: as H.264 from the graphics card, where there is one and the client can read it. If not, the
 * library codes them on the processors, but only the parts that have changed.
 *
 * libfreerdp-shadow makes every picture with progressive_compress(), always all of it, and Ubuntu builds it without
 * H.264. So this program has a function of the same name, which the library then calls. When the library sends the
 * result, our stream takes its place. Whatever goes wrong with the card, the library's own way goes on with the next
 * picture, on the same connection. */
#include "niri-rdp.h"
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <freerdp/codec/progressive.h>
#include <freerdp/codec/region.h>
#include "video.h"

#define RECTS 64

typedef struct Out {
	struct Out *next;
	Sub *s;
	rdpShadowClient *c;
	struct { /* what ours stand in for */
		psRdpgfxServerOpen open; psRdpgfxCapsAdvertise advertise; psRdpgfxCapsConfirm confirm; psRdpgfxResetGraphics reset;
		psRdpgfxSurfaceFrameCommand send; psRdpgfxFrameAcknowledge ack; pRefreshRect refresh; pSuppressOutput suppress;
	} lib;
	RDPGFX_CAPSET caps[24];
	uint32_t n_caps;
	REGION16 changed;          /* since this client's last picture. The surface's lock protects it */
	int whole;                 /* the client has nothing to build on */
	int views;                 /* H.264: 0 no, 1 as 4:2:0, 2 as 4:4:4 */
	Video *video;
	uint32_t w, h;
	/* the picture that was just made */
	enum { THEIRS, H264, NOTHING } made;
	Coded coded;
	RECTANGLE_16 rects[RECTS];
	RDPGFX_H264_QUANT_QUALITY quality[RECTS];
	uint32_t n_rects;
	/* does the client cope with H.264? */
	uint32_t since, first;     /* when it got the first one, and that one's number */
	int answered, sure;        /* it confirmed one; it worked with it for a while, now or earlier */
	uint32_t sent, seen, late; /* the last number sent and confirmed. late: up to this one, they are from before the numbers began anew */
	int counts;                /* it confirms pictures, so the library waits for it, without end */
	int doubt, could;          /* doubt: it confirmed none, so it gets the other kind. 2: from number "then" on. could: "views" before that */
	uint32_t then;
} Out;
static Out *outs;              /* under the surface's lock */
static __thread Out *mine;     /* the library serves a client with one thread, from the login to the end */

/* ---- what has changed ------------------------------------------------------- */
/* put() has just painted this. It holds the surface's lock, and so does the library while it makes a picture. */
void pictures_changed(const rdpShadowSurface *f, const RECTANGLE_16 *r)
{
	/* whole blocks: H.264 is made of them, and so the parts never overlap */
	RECTANGLE_16 b = { r->left & ~15, r->top & ~15, (r->right + 15) & ~15, (r->bottom + 15) & ~15 };
	if (b.right > f->width) b.right = f->width;
	if (b.bottom > f->height) b.bottom = f->height;
	for (Out *o = outs; o; o = o->next) {
		if (!region16_union_rect(&o->changed, &o->changed, &b)) o->whole = 1;
		if (region16_n_rects(&o->changed) > RECTS) {
			RECTANGLE_16 all = *region16_extents(&o->changed);
			region16_clear(&o->changed);
			if (!region16_union_rect(&o->changed, &o->changed, &all)) o->whole = 1;
		}
	}
}

/* ---- H.264 -------------------------------------------------------------------- */
static const char *proof(int views) { return views == 2 ? "video-444" : "video-420"; }
static int proved(int views, const char *what) { char t[16]; read_shared(proof(views), t); return !strcmp(t, what); }
static void give_up(Out *o, const char *why)
{
	LOG("pictures: %s. The processor goes on", why);
	video_close(o->video); o->video = NULL;
	o->views = 0; o->whole = 1; o->s->fast = 0; o->s->asked = 0;
}
/* 0 when a picture is ready. */
static int make(Out *o, const uint8_t *data, uint32_t stride, uint32_t w, uint32_t h)
{
	uint32_t top = 0, bottom = 0, n = 0;
	if (!video_fits(w, h)) { video_close(o->video); o->video = NULL; o->s->fast = 0; return -1; }
	if (o->since && !o->answered && (int32_t)(ms() - o->since) > 6000) { o->could = o->views; o->doubt = 1; give_up(o, "the client does not answer to H.264"); return -1; }
	for (int again = 0;; again = 1) {
		if (o->video && (o->w != w || o->h != h)) { video_close(o->video); o->video = NULL; }
		if (!o->video) { o->whole = 1; o->w = w; o->h = h; o->video = video_open(w, h, o->views); }
		const RECTANGLE_16 *r = region16_rects(&o->changed, &n), all = { 0, 0, w, h }, one = { 0, 0, 16, 16 };
		if (o->whole) { r = &all; n = 1; }
		else if (n) { top = region16_extents(&o->changed)->top; bottom = region16_extents(&o->changed)->bottom; }
		else { r = &one; n = 1; } /* the client asks for what it already has */
		if (n > RECTS) { give_up(o, "too many parts"); return -1; }
		memcpy(o->rects, r, n * sizeof *r);
		if (o->video && !video_code(o->video, data, stride, top, bottom, o->whole, &o->coded)) break;
		/* perhaps only this picture went wrong: once with a new session */
		video_close(o->video); o->video = NULL;
		if (again) { give_up(o, "the graphics card does not work"); return -1; }
	}
	for (uint32_t i = 0; i < n; i++) o->quality[i] = (RDPGFX_H264_QUANT_QUALITY){ .qp = video_quality, .qualityVal = 100 };
	o->n_rects = n; o->s->fast = 1;
	return 0;
}
/* Does the client show what it is sent? It confirms every picture, also when its window stays black. But whoever sees
 * nothing closes the window and is back at once, while somebody who is done for now is not. */
static pthread_mutex_t gone_lock = PTHREAD_MUTEX_INITIALIZER;
static struct { int views, times; uint32_t at; } gone; /* who left soon after the first H.264, and how many in a row */
/* The client is going. by_itself: it was neither replaced nor sent away, and its network is there. */
static void judge(const Out *o, int by_itself)
{
	const int views = o->views ? o->views : o->doubt ? o->could : 0; /* in doubt: it has confirmed neither this kind nor the other since */
	if (!o->since || !views || !by_itself) return;
	pthread_mutex_lock(&gone_lock);
	if ((int32_t)(ms() - o->since) > 60000) gone.times = 0;
	else { gone.times = gone.views == views ? gone.times + 1 : 1; gone.views = views; gone.at = ms(); }
	pthread_mutex_unlock(&gone_lock);
}
/* Is this kind no good for this client? */
static int refused(int views)
{
	if (proved(views, "broken")) return 1;
	pthread_mutex_lock(&gone_lock);
	if (gone.views != views || ms() - gone.at >= 120000) gone.times = 0; /* only who is back at once, and for the same thing */
	/* 4:2:0 is known to work with the Mac's client, so it has to fail twice, and so has what worked here before */
	const int bad = gone.times > (views == 1 || proved(views, "works"));
	if (bad) {
		gone.times = 0;
		write_shared(proof(views), "broken");
		LOG("pictures: the client left soon after the first H.264 and is back. It gets the other kind from now on");
	}
	pthread_mutex_unlock(&gone_lock);
	return bad;
}

/* ---- in place of the library ---------------------------------------------------- */
int progressive_compress(PROGRESSIVE_CONTEXT *p, const BYTE *data, UINT32 size, UINT32 format, UINT32 w, UINT32 h, UINT32 stride, const REGION16 *region, BYTE **out, UINT32 *out_size)
{
	static __typeof__(progressive_compress) *library;
	static BYTE nothing[4];
	Out *o = mine;
	if (!library && !(library = dlsym(RTLD_NEXT, "progressive_compress"))) abort();
	if (!o || o->c->inLobby) { if (o) o->whole = 1; return library(p, data, size, format, w, h, stride, region, out, out_size); }
	const rdpShadowSurface *f = o->c->server->surface;
	o->made = THEIRS;
	if (w != f->width || h != f->height || stride < w * 4) { /* the size has just changed, and the client does not know yet */
		o->whole = 1; o->made = NOTHING;
		*out = nothing; *out_size = sizeof nothing;
		return 1;
	}
	if (o->views && (format == PIXEL_FORMAT_BGRX32 || format == PIXEL_FORMAT_BGRA32) && !make(o, data, stride, w, h)) {
		o->made = H264;
		*out = nothing; *out_size = sizeof nothing;
	} else {
		RECTANGLE_16 one = { 0, 0, w < 64 ? w : 64, h < 64 ? h : 64 };
		if (!o->whole && region16_is_empty(&o->changed) && !region16_union_rect(&o->changed, &o->changed, &one)) o->whole = 1;
		int r = library(p, data, size, format, w, h, stride, o->whole ? region : &o->changed, out, out_size);
		if (r <= 0) { o->whole = 1; return r; }
	}
	o->whole = 0;
	region16_clear(&o->changed);
	return 1;
}
static UINT send_frame(RdpgfxServerContext *g, const RDPGFX_SURFACE_COMMAND *cmd, const RDPGFX_START_FRAME_PDU *start, const RDPGFX_END_FRAME_PDU *end)
{
	Out *o = mine;
	int made = o->made;
	o->sent = start->frameId;
	o->made = THEIRS;
	if (made == NOTHING) { UINT r = g->StartFrame(g, start); return r ? r : g->EndFrame(g, end); }
	if (made == THEIRS) {
		if (o->doubt == 1) { o->doubt = 2; o->then = start->frameId; }
		return o->lib.send(g, cmd, start, end);
	}
	RDPGFX_SURFACE_COMMAND ours = *cmd;
	RDPGFX_AVC420_BITMAP_STREAM one = { { o->n_rects, o->rects, o->quality }, o->coded.size[0], o->coded.data[0] };
	RDPGFX_AVC444_BITMAP_STREAM both = { .LC = 0, .bitstream = { one, { one.meta, o->coded.size[1], o->coded.data[1] } } };
	const uint32_t head = 4 + o->n_rects * 10;
	both.cbAvc420EncodedBitstream1 = head + one.length;
	ours.data = NULL;
	if (o->views == 2) { ours.codecId = RDPGFX_CODECID_AVC444v2; ours.extra = &both; ours.length = 4 + 2 * head + o->coded.size[0] + o->coded.size[1]; }
	else { ours.codecId = RDPGFX_CODECID_AVC420; ours.extra = &one; ours.length = head + one.length; }
	if (!o->since) {
		o->since = ms() | 1; o->first = start->frameId; o->s->asked = o->since;
		LOG("pictures: H.264 from the graphics card, %ux%u, %s", o->w, o->h, o->views == 2 ? "4:4:4" : "4:2:0");
	}
	/* minutes later it is still here, and its user does something with what it shows */
	if (!o->sure && o->answered && ms() - o->since > 300000 && (int32_t)(o->s->touched - o->since) > 240000) { o->sure = 1; write_shared(proof(o->views), "works"); }
	UINT r = o->lib.send(g, &ours, start, end);
	/* Until H.264 is known to work, make() has to be asked again: never more than 5 unconfirmed ones then, which also is 5 a second */
	if (!r && o->counts && !o->answered && (int32_t)(start->frameId - o->first) > 4) r = o->lib.ack(g, &(RDPGFX_FRAME_ACKNOWLEDGE_PDU){ .frameId = start->frameId - 5 });
	return r;
}
static UINT on_ack(RdpgfxServerContext *g, const RDPGFX_FRAME_ACKNOWLEDGE_PDU *pdu)
{
	Out *o = mine;
	int old = pdu->frameId > o->seen && pdu->frameId <= o->late;
	o->seen = pdu->frameId;
	if (old) return o->lib.ack(g, pdu); /* about another kind of picture, perhaps */
	o->late = 0;
	if (o->since && !o->answered && !o->doubt && (int32_t)(pdu->frameId - o->first) >= 0) { o->answered = 1; o->s->asked = 0; LOG("pictures: the client took the first one after %u ms", ms() - o->since); }
	else if (o->doubt == 1 || (o->doubt && (int32_t)(pdu->frameId - o->then) < 0)) { LOG("pictures: it was only the network"); o->doubt = 0; o->answered = 1; o->views = o->could; o->whole = 1; }
	else if (o->doubt == 2) { LOG("pictures: the client takes only the other kind"); o->doubt = 0; o->since = 0; write_shared(proof(o->could), "broken"); }
	o->counts = pdu->queueDepth != SUSPEND_FRAME_ACKNOWLEDGEMENT;
	return o->lib.ack(g, pdu);
}

/* ---- what the client can read --------------------------------------------------- */
static UINT on_advertise(RdpgfxServerContext *g, const RDPGFX_CAPS_ADVERTISE_PDU *pdu)
{
	Out *o = mine;
	char list[400] = "";
	size_t n = 0;
	o->n_caps = pdu->capsSetCount < 24 ? pdu->capsSetCount : 24;
	memcpy(o->caps, pdu->capsSets, o->n_caps * sizeof *o->caps);
	for (uint32_t i = 0; i < o->n_caps && n < sizeof list - 24; i++) n += snprintf(list + n, sizeof list - n, " %x:%x", o->caps[i].version, o->caps[i].flags);
	LOG("pictures: the client reads%s", list);
	o->whole = 1; /* this may come again in the middle of a connection, and then nothing it has can be relied on */
	return o->lib.advertise(g, pdu);
}
/* 2: 4:4:4. Every client that knows the newest versions claims to read it. But one that refuses H.264 altogether in the
 * first versions with 4:4:4 (10 to 10.3), as the Mac's does, means: only 4:2:0. Then the user can still ask for it. */
static int can_read(const Out *o, uint32_t version, uint32_t flags, int asked)
{
	if (version == RDPGFX_CAPVERSION_81) return (flags & RDPGFX_CAPS_FLAG_AVC420_ENABLED) != 0;
	if (version < RDPGFX_CAPVERSION_10 || (version != RDPGFX_CAPVERSION_101 && (flags & RDPGFX_CAPS_FLAG_AVC_DISABLED))) return 0;
	if (flags & RDPGFX_CAPS_FLAG_AVC_THINCLIENT) return 1;
	for (uint32_t i = 0; i < o->n_caps; i++) {
		uint32_t v = o->caps[i].version;
		if ((v == RDPGFX_CAPVERSION_10 || v == RDPGFX_CAPVERSION_102 || v == RDPGFX_CAPVERSION_103) && (o->caps[i].flags & RDPGFX_CAPS_FLAG_AVC_DISABLED)) return asked ? 2 : 1;
	}
	return 2;
}
static UINT on_confirm(RdpgfxServerContext *g, const RDPGFX_CAPS_CONFIRM_PDU *pdu)
{
	Out *o = mine;
	rdpSettings *set = o->c->context.settings;
	RDPGFX_CAPSET caps = *pdu->capsSet;
	RDPGFX_CAPS_CONFIRM_PDU ours = { &caps };
	uint32_t flags = RDPGFX_CAPS_FLAG_AVC_DISABLED;
	char choice[16];
	for (uint32_t i = 0; i < o->n_caps; i++) if (o->caps[i].version == caps.version) flags = o->caps[i].flags; /* as the client said it. The library has crossed H.264 out */
	if (!freerdp_settings_set_bool(set, FreeRDP_RemoteFxCodec, FALSE)) LOG("pictures: RemoteFX stays"); /* the library would prefer it, and it is larger */
	read_shared("remote-video", choice); /* from the settings app: "off", "full" (4:4:4), or nothing */
	int views = !strcmp(choice, "off") ? 0 : can_read(o, caps.version, flags, !strcmp(choice, "full"));
	while (views && refused(views)) views--;
	if (views != o->views) { video_close(o->video); o->video = NULL; o->since = 0; o->answered = 0; o->s->fast = 0; o->s->asked = 0; }
	o->views = views; o->whole = 1; o->doubt = 0; o->sure = views && proved(views, "works");
	if (views && !o->video) { /* now, while nobody waits for the surface */
		o->w = freerdp_settings_get_uint32(set, FreeRDP_DesktopWidth); o->h = freerdp_settings_get_uint32(set, FreeRDP_DesktopHeight);
		if (video_fits(o->w, o->h) && !(o->video = video_open(o->w, o->h, views))) o->views = 0;
	}
	if (o->views) caps.flags = flags;
	else LOG("pictures: made by the processor");
	return o->lib.confirm(g, &ours);
}
static UINT on_reset(RdpgfxServerContext *g, const RDPGFX_RESET_GRAPHICS_PDU *pdu)
{
	Out *o = mine;
	o->whole = 1; o->first = 0; o->doubt = 0; /* the numbers begin anew */
	o->late = o->seen ? o->sent : 0;
	if (!o->answered) o->since = 0;           /* and so does the wait: late answers to the old numbers must not count for other pictures */
	return o->lib.reset(g, pdu);
}
static BOOL on_refresh(rdpContext *c, BYTE n, const RECTANGLE_16 *areas) { mine->whole = 1; return mine->lib.refresh(c, n, areas); }
static BOOL on_suppress(rdpContext *c, BYTE allow, const RECTANGLE_16 *area) { mine->whole = 1; return mine->lib.suppress(c, allow, area); }
static BOOL on_open(RdpgfxServerContext *g)
{
	Out *o = mine;
	if (g->CapsAdvertise != on_advertise) { o->lib.advertise = g->CapsAdvertise; g->CapsAdvertise = on_advertise; }
	if (g->FrameAcknowledge != on_ack) { o->lib.ack = g->FrameAcknowledge; g->FrameAcknowledge = on_ack; }
	return o->lib.open(g);
}

/* ---- coming and going, both on the client's thread ------------------------------- */
void pictures_start(Sub *s, rdpShadowClient *c)
{
	RdpgfxServerContext *g = c->rdpgfx;
	rdpUpdate *u = c->context.update;
	rdpShadowSurface *f = c->server->surface;
	Out *o = g && u->RefreshRect && u->SuppressOutput ? calloc(1, sizeof *o) : NULL;
	if (!o) return; /* a client without this channel gets bitmaps */
	o->s = s; o->c = c; o->whole = 1;
	region16_init(&o->changed);
	o->lib.open = g->Open; g->Open = on_open;
	o->lib.confirm = g->CapsConfirm; g->CapsConfirm = on_confirm;
	o->lib.reset = g->ResetGraphics; g->ResetGraphics = on_reset;
	o->lib.send = g->SurfaceFrameCommand; g->SurfaceFrameCommand = send_frame;
	o->lib.refresh = u->RefreshRect; u->RefreshRect = on_refresh;
	o->lib.suppress = u->SuppressOutput; u->SuppressOutput = on_suppress;
	mine = o;
	EnterCriticalSection(&f->lock);
	o->next = outs; outs = o;
	LeaveCriticalSection(&f->lock);
}
int pictures_stop(rdpShadowClient *c, int by_itself)
{
	Out *o = mine;
	rdpShadowSurface *f = c->server->surface;
	if (!o) return 0;
	EnterCriticalSection(&f->lock);
	for (Out **p = &outs; *p; p = &(*p)->next) if (*p == o) { *p = o->next; break; }
	LeaveCriticalSection(&f->lock);
	judge(o, by_itself);
	const int on_trial = o->since && (o->views || o->doubt) && !o->sure;
	video_close(o->video);
	o->s->fast = 0; o->s->asked = 0;
	region16_uninit(&o->changed);
	mine = NULL;
	free(o);
	return on_trial;
}
