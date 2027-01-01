/* Copied text in both directions. */
#include "niri-rdp.h"
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <winpr/string.h>
#include <winpr/user.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/channels/wtsvc.h>
#include "ext-data-control-v1.h"

#define LIMIT (32u << 20)
#define MARK "application/x-niri-rdp" /* so that we do not send the Mac its own text back */
static const char *const kinds[] = { "text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING", MARK };

/* ---- the Mac's side. These run on the channel's own thread ------------------- */
static UINT from_mac_list(CliprdrServerContext *k, const CLIPRDR_FORMAT_LIST *l)
{
	Sub *s = k->custom;
	CLIPRDR_FORMAT_LIST_RESPONSE ok = { .common = { .msgType = CB_FORMAT_LIST_RESPONSE, .msgFlags = CB_RESPONSE_OK } };
	UINT e = k->ServerFormatListResponse(k, &ok);
	pthread_mutex_lock(&s->who);
	for (int i = 0; i < 8; i++) if (s->clips[i].clip == k && s->clips[i].c == s->holder) s->clip = k; /* the channel is up now */
	int ours = s->clip == k;
	pthread_mutex_unlock(&s->who);
	for (UINT32 i = 0; !e && ours && i < l->numFormats; i++)
		if (l->formats[i].formatId == CF_UNICODETEXT) {
			CLIPRDR_FORMAT_DATA_REQUEST ask = { .common = { .msgType = CB_FORMAT_DATA_REQUEST, .dataLen = 4 }, .requestedFormatId = CF_UNICODETEXT };
			k->lastRequestedFormatId = CF_UNICODETEXT;
			return k->ServerFormatDataRequest(k, &ask);
		}
	return e;
}
static UINT from_mac_text(CliprdrServerContext *k, const CLIPRDR_FORMAT_DATA_RESPONSE *r)
{
	Sub *s = k->custom;
	size_t n = 0, bytes = r->common.dataLen;
	if (!(r->common.msgFlags & CB_RESPONSE_OK) || !r->requestedFormatData || bytes < 2 || bytes > LIMIT) return CHANNEL_RC_OK;
	WCHAR *w = malloc(bytes);
	if (!w) return CHANNEL_RC_OK;
	memcpy(w, r->requestedFormatData, bytes);
	size_t len = 0;
	while (len < bytes / 2 && w[len]) len++;
	char *t = len ? ConvertWCharNToUtf8Alloc(w, len, &n) : NULL;
	free(w);
	if (!t) return CHANNEL_RC_OK;
	size_t o = 0;
	for (size_t i = 0; i < n; i++) if (t[i] != '\r' || (i + 1 < n && t[i + 1] != '\n')) t[o++] = t[i] == '\r' ? '\n' : t[i];
	pthread_mutex_lock(&s->who);
	if (s->clip == k) { free(s->clip_in); s->clip_in = t; s->clip_in_len = o; s->clip_in_new = 1; t = NULL; }
	pthread_mutex_unlock(&s->who);
	free(t);
	poke(s);
	return CHANNEL_RC_OK;
}
static UINT mac_wants(CliprdrServerContext *k, const CLIPRDR_FORMAT_DATA_REQUEST *q)
{
	Sub *s = k->custom;
	CLIPRDR_FORMAT_DATA_RESPONSE r = { .common = { .msgType = CB_FORMAT_DATA_RESPONSE, .msgFlags = CB_RESPONSE_FAIL } };
	WCHAR *w = NULL;
	char *t = NULL;
	size_t o = 0, n = 0;
	pthread_mutex_lock(&s->who);
	if (s->clip == k && q->requestedFormatId == CF_UNICODETEXT && s->clip_out && (t = malloc(s->clip_out_len * 2 + 1)))
		for (size_t i = 0; i < s->clip_out_len; i++) {
			if (s->clip_out[i] == '\n' && (!i || s->clip_out[i - 1] != '\r')) t[o++] = '\r';
			t[o++] = s->clip_out[i];
		}
	pthread_mutex_unlock(&s->who);
	if (t && (w = ConvertUtf8NToWCharAlloc(t, o, &n))) { r.common.msgFlags = CB_RESPONSE_OK; r.common.dataLen = (n + 1) * sizeof *w; r.requestedFormatData = (BYTE *)w; }
	UINT e = k->ServerFormatDataResponse(k, &r);
	free(t); free(w);
	return e;
}
static UINT caps(CliprdrServerContext *k, const CLIPRDR_CAPABILITIES *c) { return CHANNEL_RC_OK; }
static UINT list_ok(CliprdrServerContext *k, const CLIPRDR_FORMAT_LIST_RESPONSE *r) { return CHANNEL_RC_OK; }

void clip_client_start(Sub *s, rdpShadowClient *c)
{
	if (!WTSVirtualChannelManagerIsChannelJoined(c->vcm, CLIPRDR_SVC_CHANNEL_NAME)) return;
	CliprdrServerContext *k = cliprdr_server_context_new(c->vcm);
	if (!k) return;
	k->custom = s; k->rdpcontext = &c->context;
	k->useLongFormatNames = TRUE; k->streamFileClipEnabled = FALSE; k->fileClipNoFilePaths = FALSE; k->canLockClipData = FALSE; k->hasHugeFileSupport = FALSE;
	k->autoInitializationSequence = TRUE;
	k->ClientCapabilities = caps; k->ClientFormatList = from_mac_list; k->ClientFormatListResponse = list_ok;
	k->ClientFormatDataRequest = mac_wants; k->ClientFormatDataResponse = from_mac_text;
	int slot = -1;
	pthread_mutex_lock(&s->who);
	for (int i = 0; i < 8 && slot < 0; i++) if (!s->clips[i].c) { slot = i; s->clips[i].c = c; s->clips[i].clip = k; }
	pthread_mutex_unlock(&s->who);
	if (slot < 0) { cliprdr_server_context_free(k); return; }
	if (k->Start(k) != CHANNEL_RC_OK) { LOG("no clipboard with this client"); clip_client_stop(s, c); }
}
void clip_client_stop(Sub *s, rdpShadowClient *c)
{
	CliprdrServerContext *k = NULL;
	pthread_mutex_lock(&s->who);
	for (int i = 0; i < 8; i++) if (s->clips[i].c == c) { k = s->clips[i].clip; s->clips[i].c = NULL; s->clips[i].clip = NULL; }
	if (k && s->clip == k) s->clip = NULL;
	pthread_mutex_unlock(&s->who);
	if (k) { k->Stop(k); cliprdr_server_context_free(k); } /* waits for the channel's thread */
}

/* ---- niri's side. Main loop only ------------------------------------------------ */
typedef struct { int fd; size_t n; char *t; } Writer;
static void *writer(void *arg)
{
	Writer *w = arg;
	for (size_t o = 0; o < w->n;) { ssize_t r = write(w->fd, w->t + o, w->n - o); if (r <= 0) { if (r < 0 && errno == EINTR) continue; break; } o += r; }
	close(w->fd); free(w->t); free(w);
	return NULL;
}
static void src_send(void *d, struct ext_data_control_source_v1 *x, const char *kind, int32_t fd)
{
	Sub *s = d;
	Writer *w = calloc(1, sizeof *w);
	pthread_t t;
	pthread_mutex_lock(&s->who);
	if (w && s->clip_in && strcmp(kind, MARK) && (w->t = malloc(s->clip_in_len + 1))) { memcpy(w->t, s->clip_in, s->clip_in_len); w->n = s->clip_in_len; }
	pthread_mutex_unlock(&s->who);
	if (!w) { close(fd); return; }
	w->fd = fd;
	if (pthread_create(&t, NULL, writer, w)) { close(fd); free(w->t); free(w); } /* on its own, so that a slow program cannot stop the picture */
	else pthread_detach(t);
}
static void src_cancelled(void *d, struct ext_data_control_source_v1 *x) { Sub *s = d; if (s->clip_source == x) s->clip_source = NULL; ext_data_control_source_v1_destroy(x); }
static const struct ext_data_control_source_v1_listener source_listener = { src_send, src_cancelled };

static void of_offer(void *d, struct ext_data_control_offer_v1 *o, const char *kind)
{
	Sub *s = d;
	if (!strcmp(kind, kinds[0])) s->offer_text = 1;
	if (!strcmp(kind, MARK)) s->offer_ours = 1;
	if (!strcmp(kind, "x-kde-passwordManagerHint")) s->offer_secret = 1;
}
static const struct ext_data_control_offer_v1_listener offer_listener = { of_offer };

static void dv_offer(void *d, struct ext_data_control_device_v1 *x, struct ext_data_control_offer_v1 *o)
{
	Sub *s = d;
	s->offer_text = s->offer_ours = s->offer_secret = 0;
	ext_data_control_offer_v1_add_listener(o, &offer_listener, s);
}
static void stop_reading(Sub *s) { if (s->clip_pipe >= 0) close(s->clip_pipe); s->clip_pipe = -1; free(s->clip_reading); s->clip_reading = NULL; s->clip_reading_len = 0; }
static void dv_selection(void *d, struct ext_data_control_device_v1 *x, struct ext_data_control_offer_v1 *o)
{
	Sub *s = d;
	int p[2];
	stop_reading(s);
	if (s->clip_offer) ext_data_control_offer_v1_destroy(s->clip_offer);
	s->clip_offer = o;
	if (!o || !s->offer_text || s->offer_ours || s->offer_secret || pipe2(p, O_CLOEXEC)) return;
	fcntl(p[0], F_SETFL, O_NONBLOCK);
	ext_data_control_offer_v1_receive(o, kinds[0], p[1]);
	close(p[1]);
	s->clip_pipe = p[0];
}
static void dv_finished(void *d, struct ext_data_control_device_v1 *x) {}
static void dv_primary(void *d, struct ext_data_control_device_v1 *x, struct ext_data_control_offer_v1 *o) { if (o) ext_data_control_offer_v1_destroy(o); }
static const struct ext_data_control_device_v1_listener device_listener = { dv_offer, dv_selection, dv_finished, dv_primary };

/* the program that owns the text writes it to us piece by piece */
static void read_some(Sub *s)
{
	char b[65536];
	ssize_t r;
	while ((r = read(s->clip_pipe, b, sizeof b)) > 0) {
		char *n = s->clip_reading_len + r <= LIMIT ? realloc(s->clip_reading, s->clip_reading_len + r) : NULL;
		if (!n) { stop_reading(s); return; }
		s->clip_reading = n; memcpy(n + s->clip_reading_len, b, r); s->clip_reading_len += r;
	}
	if (r < 0 && (errno == EAGAIN || errno == EINTR)) return;
	if (r == 0 && s->clip_reading_len) {
		CLIPRDR_FORMAT f = { CF_UNICODETEXT, NULL };
		CLIPRDR_FORMAT_LIST l = { .common = { .msgType = CB_FORMAT_LIST }, .numFormats = 1, .formats = &f };
		pthread_mutex_lock(&s->who);
		free(s->clip_out); s->clip_out = s->clip_reading; s->clip_out_len = s->clip_reading_len; s->clip_reading = NULL;
		if (s->clip && s->clip->ServerFormatList(s->clip, &l) != CHANNEL_RC_OK) LOG("could not offer the copied text");
		pthread_mutex_unlock(&s->who);
	}
	stop_reading(s);
}
/* called when the pipe has something, and on every turn of the main loop */
void clip_pump(Sub *s)
{
	if (s->clip_pipe >= 0) read_some(s);
	pthread_mutex_lock(&s->who);
	int fresh = s->clip_in_new && s->clip_device;
	if (fresh) s->clip_in_new = 0;
	pthread_mutex_unlock(&s->who);
	if (!fresh) return;
	struct ext_data_control_source_v1 *n = ext_data_control_manager_v1_create_data_source(s->clipboards);
	ext_data_control_source_v1_add_listener(n, &source_listener, s);
	for (size_t i = 0; i < sizeof kinds / sizeof *kinds; i++) ext_data_control_source_v1_offer(n, kinds[i]);
	ext_data_control_device_v1_set_selection(s->clip_device, n);
	s->clip_source = n; /* the one before gets "cancelled" and is destroyed there */
}
void clip_niri_start(Sub *s)
{
	s->clip_pipe = -1;
	if (!s->clipboards) return;
	s->clip_device = ext_data_control_manager_v1_get_data_device(s->clipboards, s->seat);
	ext_data_control_device_v1_add_listener(s->clip_device, &device_listener, s);
}
void clip_niri_stop(Sub *s)
{
	stop_reading(s);
	s->clip_device = NULL; s->clip_offer = NULL; s->clip_source = NULL;
}
