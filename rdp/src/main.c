/* The RDP server: who may come in, and what the connected client sees. */
#include "niri-rdp.h"
#include "video.h"
#include <errno.h>
#include <fcntl.h>
#include <malloc.h>
#include <poll.h>
#include <pwd.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <linux/sockios.h>
#include <security/pam_appl.h>
#include <freerdp/codec/color.h>
#include <freerdp/codec/region.h>
#include <freerdp/error.h>

static Sub *the_sub;
static char me[256];

uint32_t ms(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1000u + t.tv_nsec / 1000000u; }
void poke(Sub *s) { uint64_t one = 1; if (write(s->wake, &one, sizeof one) < 0) {} }
int is_holder(Sub *s, rdpShadowClient *c) { pthread_mutex_lock(&s->who); int yes = s->holder == c; pthread_mutex_unlock(&s->who); return yes; }

/* ---- the picture that all clients are sent from ----------------------------- */
BOOL put(Sub *s, const uint8_t *data, uint32_t format, uint32_t stride, RECTANGLE_16 r, int flip)
{
	rdpShadowSurface *f = s->common.server->surface;
	if (r.right > f->width) r.right = f->width;
	if (r.bottom > f->height) r.bottom = f->height;
	if (r.left >= r.right || r.top >= r.bottom) return FALSE;
	EnterCriticalSection(&f->lock);
	BOOL ok = freerdp_image_copy_no_overlap(f->data, f->format, f->scanline, r.left, r.top, r.right - r.left, r.bottom - r.top,
		data, format, stride, r.left, r.top, NULL, flip ? FREERDP_FLIP_VERTICAL : FREERDP_FLIP_NONE);
	ok = ok && region16_union_rect(&f->invalidRegion, &f->invalidRegion, &r);
	pictures_changed(f, &r);
	LeaveCriticalSection(&f->lock);
	return ok;
}
void show(Sub *s)
{
	rdpShadowSurface *f = s->common.server->surface;
	uint32_t t = ms();
	shadow_subsystem_frame_update(&s->common); /* returns when every client has taken it, or after a second */
	s->again = ms() - t >= 1000;
	if (s->again) return; /* the network pauses: keep the marks, so that nothing is missing later */
	EnterCriticalSection(&f->lock);
	region16_clear(&f->invalidRegion);
	LeaveCriticalSection(&f->lock);
}
/* Cursor and sound go only to the client that is logged in. Sound waits in its queue only up to a limit. */
void post_to_holder(Sub *s, uint32_t type, SHADOW_MSG_OUT *m)
{
	wArrayList *all = s->common.server->clients;
	int tried = 0;
	ArrayList_Lock(all);
	pthread_mutex_lock(&s->who); rdpShadowClient *c = s->holder; pthread_mutex_unlock(&s->who);
	if (c && ArrayList_Contains(all, c) && (type != SHADOW_MSG_OUT_AUDIO_OUT_SAMPLES_ID || MessageQueue_Size(c->MsgQueue) < 50)) { tried = 1; if (shadow_client_post_msg(c, NULL, type, m, NULL)) {} }
	ArrayList_Unlock(all);
	if (!tried) m->Free(type, m);
}
static void set_monitor(Sub *s, uint32_t w, uint32_t h)
{
	MONITOR_DEF m = { 0, 0, w - 1, h - 1, 1 };
	s->common.numMonitors = 1; s->common.monitors[0] = m; s->common.virtualScreen = m;
}
BOOL set_size(Sub *s, uint32_t w, uint32_t h)
{
	rdpShadowServer *server = s->common.server;
	rdpShadowSurface *f = server->surface;
	if (f->width == w && f->height == h) return TRUE;
	set_monitor(s, w, h);
	/* A client that is just leaving may still be sent a picture of its own size from here. So the memory
	 * always has room for the largest size a client can ask for. */
	const size_t most = 3840u * 4 * (2400 + 64);
	EnterCriticalSection(&f->lock);
	BOOL ok = shadow_screen_resize(server->screen);
	if (ok && (size_t)f->scanline * (h + 3) < most) { BYTE *b = realloc(f->data, most); if (b) f->data = b; }
	LeaveCriticalSection(&f->lock);
	if (ok) LOG("size is now %ux%u", w, h); else LOG("could not change the size to %ux%u", w, h);
	return ok;
}

/* The client's own thread asks this: a duplicate of the socket, or -1. */
static int socket_of(rdpShadowClient *c)
{
	HANDLE h[32];
	freerdp_peer *p = c->context.peer;
	DWORD n = p ? p->GetEventHandles(p, h, 32) : 0;
	for (DWORD i = 0; i < n; i++) {
		struct stat st;
		int fd = GetEventFileDescriptor(h[i]);
		if (fd >= 0 && !fstat(fd, &st) && S_ISSOCK(st.st_mode)) return fcntl(fd, F_DUPFD_CLOEXEC, 3);
	}
	return -1;
}

/* Ends a client's connection and tells it why, so that it does not simply connect again. */
void kick(Sub *s, rdpShadowClient *c, int sock, uint32_t why)
{
	wArrayList *all = s->common.server->clients;
	struct pollfd out = { sock, POLLOUT, 0 };
	int deaf = sock >= 0 && poll(&out, 1, 300) == 0; /* its network is gone: saying goodbye would take seconds */
	ArrayList_Lock(all);
	if (c && ArrayList_Contains(all, c)) {
		freerdp_peer *p = c->context.peer;
		if (deaf) { LOG("the client does not listen any more"); shutdown(sock, SHUT_RDWR); }
		else {
			freerdp_set_error_info(c->context.rdp, why); /* sent first: after Close the client does not read it any more */
			if (!freerdp_send_error_info(c->context.rdp) || !p->Close(p)) LOG("could not say goodbye to the client");
		}
		MessageQueue_PostQuit(c->MsgQueue, 0);
	}
	ArrayList_Unlock(all);
}

/* ---- who may come in ------------------------------------------------------ */
static int talk(int n, const struct pam_message **msg, struct pam_response **resp, void *password)
{
	struct pam_response *r = calloc(n, sizeof *r);
	if (!r) return PAM_BUF_ERR;
	for (int i = 0; i < n; i++)
		if (msg[i]->msg_style == PAM_PROMPT_ECHO_OFF) r[i].resp = strdup(password);
	*resp = r;
	return PAM_SUCCESS;
}
static int password_ok(const char *password, const char *from)
{
	pam_handle_t *h = NULL;
	struct pam_conv conv = { talk, (void *)password };
	int e = pam_start("niri-rdp", me, &conv, &h);
	if (e == PAM_SUCCESS && from) pam_set_item(h, PAM_RHOST, from);
	if (e == PAM_SUCCESS) e = pam_authenticate(h, PAM_SILENT | PAM_DISALLOW_NULL_AUTHTOK);
	if (e == PAM_SUCCESS) e = pam_acct_mgmt(h, PAM_SILENT);
	if (e != PAM_SUCCESS) LOG("password check: %s", pam_strerror(NULL, e));
	if (h) pam_end(h, e);
	return e == PAM_SUCCESS;
}
/* ---- small files shared with the settings app (settings/niri-settings) --------- */
static void shared(char path[512], const char *name) { snprintf(path, 512, "%s/.local/state/niri-settings/%s", getenv("HOME") ? getenv("HOME") : "", name); }
void read_shared(const char *name, char text[16])
{
	char path[512];
	size_t n = 0;
	shared(path, name);
	FILE *f = fopen(path, "re");
	if (f) { n = fread(text, 1, 15, f); fclose(f); }
	if (n && text[n - 1] == '\n') n--;
	text[n] = 0;
}
/* The chosen scale, or what the client asked for. */
static uint32_t scale_for(uint32_t asked)
{
	char text[16];
	read_shared("remote-scale", text);
	long chosen = strtol(text, NULL, 10);
	if (chosen >= 50 && chosen <= 300) return chosen;
	return asked < 100 || asked > 300 ? 100 : asked;
}
/* Puts the chosen size in place of the client's own, if there is a proper one. */
static void size_for(uint32_t *w, uint32_t *h)
{
	char text[16], proper[32];
	unsigned a, b;
	read_shared("remote-size", text);
	if (sscanf(text, "%4ux%4u", &a, &b) != 2 || a < 640 || a > 3840 || b < 480 || b > 2400) return;
	snprintf(proper, sizeof proper, "%ux%u", a, b);
	if (!strcmp(text, proper)) { *w = a; *h = b; }
}
void write_shared(const char *name, const char *text)
{
	char path[512], new[516];
	shared(path, name); snprintf(new, sizeof new, "%s.new", path);
	for (char *p = path; (p = strchr(p + 1, '/'));) { *p = 0; mkdir(path, 0700); *p = '/'; }
	FILE *f = fopen(new, "we"); /* mode 0600, see umask() in main */
	int ok = f && fputs(text, f) >= 0;
	if (f && fclose(f)) ok = 0;
	if (!ok || rename(new, path)) LOG("could not write %s: %s", path, strerror(errno));
}
/* The settings app offers this size as "fit to the Mac window". */
static void note_client_size(uint32_t w, uint32_t h)
{
	char text[32];
	snprintf(text, sizeof text, "%ux%u", w, h);
	write_shared("client-size", text);
}
/* A size that does not work would lock the user out at every login. So it must not be used again. */
static void drop_chosen_size(const char *why)
{
	char path[512], failed[512];
	shared(path, "remote-size"); shared(failed, "remote-size.failed");
	if (!rename(path, failed)) LOG("%s with the chosen size: back to the client's own from now on", why);
}

static int on_login(rdpShadowSubsystem *sub, rdpShadowClient *c, const char *user, const char *domain, const char *password)
{
	/* one guess at a time from each address: somebody who guesses wrong only holds up himself */
	static pthread_mutex_t turn[32] = { [0 ... 31] = PTHREAD_MUTEX_INITIALIZER };
	Sub *s = (Sub *)sub;
	rdpSettings *set = c->context.settings;
	const char *from = c->context.peer ? c->context.peer->hostname : "?";
	unsigned n = 0;
	for (const char *p = from; *p; p++) n = n * 31 + (unsigned char)*p;
	int ok = 0;
	pthread_mutex_lock(&turn[n % 32]);
	if (user && password && *password && strlen(password) < sizeof s->password && !strcasecmp(user, me)) ok = password_ok(password, from);
	if (!ok) sleep(2);
	pthread_mutex_unlock(&turn[n % 32]);
	LOG("login from %s %s", from, ok ? "accepted" : "refused");
	if (!ok) return -1;
	int sock = socket_of(c);
	struct pollfd alive = { sock, POLLRDHUP, 0 };
	if (sock >= 0 && poll(&alive, 1, 0) > 0) { LOG("but it has already gone"); close(sock); return -1; }

	uint32_t w = freerdp_settings_get_uint32(set, FreeRDP_DesktopWidth), h = freerdp_settings_get_uint32(set, FreeRDP_DesktopHeight), z = freerdp_settings_get_uint32(set, FreeRDP_DesktopScaleFactor);
	LOG("client wants %ux%u at %u%%", w, h, z);
	pthread_mutex_lock(&s->who);
	rdpShadowClient *old = s->holder;
	int old_sock = s->sock;
	s->holder = c; s->sent_away = NULL; s->clip = NULL; s->sock = sock;
	s->want_w = s->own_w = w < 640 ? 640 : w > 3840 ? 3840 : w;
	s->want_h = s->own_h = h < 480 ? 480 : h > 2400 ? 2400 : h;
	size_for(&s->want_w, &s->want_h);
	s->want_scale = scale_for(z);
	s->trial = 0;
	strcpy(s->password, password);
	s->entered = 1;
	pthread_mutex_unlock(&s->who);
	poke(s);
	if (old) { LOG("the client before gives way"); kick(s, old, old_sock, ERRINFO_DISCONNECTED_BY_OTHER_CONNECTION); }
	if (old_sock >= 0) close(old_sock);
	/* let the main loop set the size first: then the client starts with the right one */
	struct timespec until; clock_gettime(CLOCK_REALTIME, &until); until.tv_sec += 6;
	pthread_mutex_lock(&s->who);
	while (s->entered && !s->stop) if (pthread_cond_timedwait(&s->settled, &s->who, &until)) break;
	pthread_mutex_unlock(&s->who);
	return 1;
}
static BOOL on_capabilities(rdpShadowSubsystem *sub, rdpShadowClient *c)
{
	/* Do not offer "send me finished characters": the Mac app would hide Shift, and with it Shift+Space */
	return freerdp_settings_set_bool(c->context.settings, FreeRDP_UnicodeInput, FALSE);
}
static BOOL on_connect(rdpShadowSubsystem *sub, rdpShadowClient *c) { clip_client_start((Sub *)sub, c); pictures_start((Sub *)sub, c); return TRUE; }
/* No sign of life for seconds: the network is gone. The client does not leave because of what it was shown.
 * Unsent bytes say nothing: a client that the picture has frozen leaves them too. */
static int lost(int sock)
{
	struct tcp_info i;
	socklen_t n = sizeof i;
	return sock >= 0 && !getsockopt(sock, IPPROTO_TCP, TCP_INFO, &i, &n) && i.tcpi_last_ack_recv > 7000;
}
static void on_disconnect(rdpShadowSubsystem *sub, rdpShadowClient *c)
{
	Sub *s = (Sub *)sub;
	clip_client_stop(s, c);
	pthread_mutex_lock(&s->who);
	int was = s->holder == c, by_itself = was && !s->stop && s->sent_away != c && !lost(s->sock), failed = was && s->trial && !s->stop && (int32_t)(ms() - s->trial) < 10000;
	if (was) { s->holder = NULL; s->left = 1; s->trial = 0; s->entered = 0; explicit_bzero(s->password, sizeof s->password); if (s->sock >= 0) close(s->sock); s->sock = -1; }
	pthread_mutex_unlock(&s->who);
	const int h264 = pictures_stop(c, by_itself);
	/* one suspect at a time: H.264 first, and the size when it fails once more without that. But H.264 stays when the client
	 * is not back at once, so after three times in a row it is the size in any case: there must be an end */
	static int spared;
	if (failed && (!h264 || ++spared > 2)) { spared = 0; drop_chosen_size("the client did not stay"); }
	else if (was && !failed) spared = 0;
	if (was) { release_all(s); poke(s); }
	LOG("client left");
}

/* ---- main loop --------------------------------------------------------------- */
static int have_client(Sub *s) { pthread_mutex_lock(&s->who); int y = s->holder != NULL; pthread_mutex_unlock(&s->who); return y; }
static void kick_holder(Sub *s, uint32_t why)
{
	pthread_mutex_lock(&s->who);
	rdpShadowClient *c = s->holder;
	s->trial = 0; /* it does not leave because of the size */
	s->sent_away = c;
	int sock = s->sock >= 0 ? fcntl(s->sock, F_DUPFD_CLOEXEC, 3) : -1;
	pthread_mutex_unlock(&s->who);
	kick(s, c, sock, why);
	if (sock >= 0) close(sock);
}
static void to(Sub *s, enum phase p, int seconds)
{
	s->yes.w = s->no.w = 0;
	s->phase = p; s->tick = 0; s->deadline = ms() + seconds * 1000;
	notice(s, p);
}

/* 1 when niri has taken this size, 0 when it keeps another one, -1 when it is gone. */
static int niri_size(Sub *s, uint32_t w, uint32_t h, const char *scale)
{
	char mode[64];
	snprintf(mode, sizeof mode, "%ux%u@60.015", w, h);
	if ((uint32_t)s->mode_w != w || (uint32_t)s->mode_h != h) RUN(4, "niri", "msg", "output", s->output_id, "custom-mode", mode);
	RUN(4, "niri", "msg", "output", s->output_id, "scale", scale);
	for (uint32_t end = ms() + 2000; ((uint32_t)s->mode_w != w || (uint32_t)s->mode_h != h) && (int32_t)(end - ms()) > 0;) if (desktop_pump(s, 50) < 0) return -1;
	if ((uint32_t)s->mode_w == w && (uint32_t)s->mode_h == h) return 1;
	LOG("niri keeps %dx%d", s->mode_w, s->mode_h);
	return 0;
}
/* Shows the running niri to the client that just came in. */
static void resume(Sub *s)
{
	char scale[16];
	int vt = current_vt();
	uint32_t w = s->want_w, h = s->want_h, t[6] = { ms() };
	if (vt != (int)desktop_vt) { if (vt) s->old_vt = vt; switch_vt(desktop_vt); }
	t[1] = ms();
	panel_light(s, 1);
	s->lid_closed = lid_closed() > 0;
	t[2] = ms();
	if (s->was_locked) lock_screen(); /* finishes a lock that could not be confirmed, or replaces one whose swaylock died */
	t[3] = ms();
	unlock_screen();
	t[4] = ms();
	s->locked = s->was_locked = s->heal = 0;
	snprintf(scale, sizeof scale, "%.2f", s->want_scale / 100.0);
	setenv("NIRI_SOCKET", s->niri_socket, 1);
	int done = niri_size(s, w, h, scale);
	pthread_mutex_lock(&s->who);
	int own = !done && s->holder && !s->entered && (w != s->own_w || h != s->own_h); /* the chosen size is not possible here: take the client's */
	if (own) { w = s->want_w = s->own_w; h = s->want_h = s->own_h; } /* the trial goes on: the client was told the chosen size, and must now change once more */
	pthread_mutex_unlock(&s->who);
	if (own) done = niri_size(s, w, h, scale);
	if (done < 0) return; /* the main loop notices too */
	t[5] = ms();
	sound_start(s);
	LOG("desktop back in %u ms (tty %u, light %u, lock %u, unlock %u, size %u, sound %u)", ms() - t[0], t[1] - t[0], t[2] - t[1], t[3] - t[2], t[4] - t[3], t[5] - t[4], ms() - t[5]);
	desktop_drop_frame(s);
	s->last_frame = ms() - 1000; s->blank_since = s->tick = ms(); s->vt_back = 0;
	pthread_mutex_lock(&s->who); if (s->trial) s->trial = ms() | 1; pthread_mutex_unlock(&s->who);
	s->phase = RUNNING;
}
/* Nobody is connected: lock niri and give the laptop its login screen back. Programs keep running. */
static void suspend(Sub *s)
{
	int vt = current_vt();
	desktop_drop_frame(s);
	release_all(s);
	s->was_locked = 1;
	if (!(s->locked = screen_locked())) {
		/* Only in front can niri confirm the lock. Do not disturb a person there: swaylock waits, and loop() looks after it. */
		int person = vt && vt != (int)desktop_vt && vt_taken_by_person(0);
		if (person) lock_later();
		/* If we left that person a dark panel, going to our tty for a moment is what brings the light back.
		 * niri takes no more keys as soon as the lock is asked for: wait for that first. */
		if (!person || (s->old_light > 0 && panel_dark() && lid_closed() == 0)) {
			if (person) usleep(1500000);
			if (vt && vt != (int)desktop_vt) { s->old_vt = vt; switch_vt(desktop_vt); }
			s->locked = !lock_screen();
		}
	}
	panel_light(s, 0);
	if (current_vt() == (int)desktop_vt) switch_vt(s->old_vt && s->old_vt != (int)desktop_vt && vt_in_use(s->old_vt) ? s->old_vt : 1);
	sound_stop();
	s->phase = IDLE; s->tick = ms(); s->quiet = 0;
	notice(s, IDLE); /* do not keep the last picture */
}
static void start(Sub *s)
{
	int vt = current_vt();
	if (vt && vt != (int)desktop_vt) s->old_vt = vt;
	keyring_ready();
	to(s, STARTING, 40);
	s->tries = 0; s->checked = ms();
	s->was_up = RUN(4, "systemctl", "--user", "-q", "is-active", "niri-compositor.service") == 0;
	if (start_desktop()) to(s, FAILED, 0);
}
static void failed(Sub *s)
{
	if (s->was_up && desktop_unit_alive()) { /* not our start: it has windows, so the user decides */
		LOG("niri runs, but does not answer");
		if (have_client(s)) to(s, HUNG, 0); else suspend(s);
		return;
	}
	LOG("niri did not start");
	RUN(10, "systemctl", "--user", "stop", "niri-compositor.service"); /* what did come up is of no use; now "try again" is a real new start */
	if (have_client(s)) to(s, FAILED, 0); else s->phase = IDLE;
}
static void open_desktop(Sub *s)
{
	int there = desktop_connect(s);
	if (!there && other_desktops(0)) to(s, ASK_GNOME, 0);
	else if (!s->anyway && vt_taken_by_person(1)) { if (there && !s->was_locked) suspend(s); to(s, BUSY, 0); }
	else if (there) resume(s);
	else start(s);
}
static void entered(Sub *s)
{
	pthread_mutex_lock(&s->who);
	uint32_t w = s->want_w, h = s->want_h, own_w = s->own_w, own_h = s->own_h;
	pthread_mutex_unlock(&s->who);
	note_client_size(own_w, own_h);
	if (s->display && desktop_pump(s, 0) < 0) { desktop_disconnect(s); s->phase = IDLE; }
	desktop_drop_frame(s);
	set_size(s, w, h);
	notice(s, s->phase == STARTING || s->phase == STOPPING_GNOME ? s->phase : IDLE); /* an old question would have dead buttons */
	pthread_mutex_lock(&s->who);
	s->entered = 0;
	/* from here on: a client that cannot cope may be gone before niri is shown */
	if (s->holder && (s->want_w != s->own_w || s->want_h != s->own_h)) s->trial = ms() | 1;
	pthread_cond_broadcast(&s->settled);
	pthread_mutex_unlock(&s->who);
	if (s->phase == STARTING || s->phase == STOPPING_GNOME) return; /* already on its way */
	open_desktop(s);
}
/* niri ended or shows nothing while the chosen size is new: then "open again" must not bring the same thing once more. */
static void give_up_chosen_size(Sub *s)
{
	pthread_mutex_lock(&s->who);
	int failed = s->trial != 0;
	if (failed) { s->want_w = s->own_w; s->want_h = s->own_h; s->trial = 0; }
	pthread_mutex_unlock(&s->who);
	if (failed) drop_chosen_size("niri did not work");
}
/* niri ended. After "log out" the client goes too; after a crash it gets a button to try again. */
static void gone(Sub *s)
{
	char how[32] = "";
	LOG("niri went away");
	pthread_mutex_lock(&s->who); int here = s->holder && !s->entered; pthread_mutex_unlock(&s->who); /* a new login is looked after by entered() */
	desktop_disconnect(s);
	sound_stop();
	s->old_light = s->locked = s->was_locked = 0; /* niri-desktop.service puts the light back */
	s->phase = IDLE;
	if (!here) return;
	usleep(300000);
	RUN_OUT(4, how, "systemctl", "--user", "show", "-p", "Result", "--value", "niri-compositor.service");
	if (!strncmp(how, "success", 7)) { notice(s, IDLE); kick_holder(s, ERRINFO_LOGOFF_BY_USER); }
	else { LOG("niri ended with: %s", how); give_up_chosen_size(s); to(s, CRASHED, 0); }
}
static void every_second(Sub *s)
{
	/* The login screen takes the laptop's screen when a monitor is plugged in. niri's picture stops then: take it back. */
	int vt = current_vt();
	if (vt == (int)desktop_vt) s->vt_away = 0;
	else if (vt) {
		if (!s->vt_away++) return; /* look again in a second: a login that has just begun is not known yet */
		if (vt_taken_by_person(0)) { LOG("somebody else is working on the laptop itself"); kick_holder(s, ERRINFO_DISCONNECTED_BY_OTHER_CONNECTION); return; }
		if (ms() - s->vt_back_since > 60000) { s->vt_back_since = ms(); s->vt_back = 0; }
		if (s->vt_back++ < 10) { LOG("taking the screen back from tty%d", vt); switch_vt(desktop_vt); panel_light(s, 1); desktop_drop_frame(s); }
		return;
	}
	/* niri also listens to the laptop's own keyboard, so whoever opens the lid must find it locked */
	int closed = lid_closed();
	if (s->lid_closed && closed == 0) { LOG("the lid was opened"); suspend(s); kick_holder(s, ERRINFO_RPC_INITIATED_DISCONNECT); return; }
	if (closed >= 0) s->lid_closed = closed;
	if (s->phase == RUNNING && !s->have_full && ms() - s->blank_since > 12000) { LOG("niri does not answer"); give_up_chosen_size(s); to(s, HUNG, 0); }
}
static void *loop(void *arg)
{
	Sub *s = arg;
	if (desktop_connect(s)) suspend(s); /* this program was restarted while niri ran: nobody is connected, so lock it */
	while (!s->stop) {
		wMessage m;
		int refresh = 0;
		while (MessageQueue_Peek(s->common.MsgPipe->In, &m, TRUE)) {
			if (m.id == SHADOW_MSG_IN_REFRESH_REQUEST_ID) refresh = 1;
			if (m.Free) m.Free(&m);
		}
		uint32_t asked = s->asked;
		if (asked && (int32_t)(ms() - asked) > 6000) { /* it may see nothing at all: make() decides with the next picture, so there must be one */
			rdpShadowSurface *f = s->common.server->surface;
			const RECTANGLE_16 any = { 0, 0, 16, 16 };
			s->asked = 0; refresh = 1;
			EnterCriticalSection(&f->lock);
			if (!region16_union_rect(&f->invalidRegion, &f->invalidRegion, &any)) LOG("no memory");
			LeaveCriticalSection(&f->lock);
		}
		if (refresh || s->again) show(s);
		if (refresh) cursor_send(s);
		pthread_mutex_lock(&s->who);
		int in = s->entered, out = s->left && !s->holder;
		s->left = 0;
		pthread_mutex_unlock(&s->who);
		if (out && (s->phase == RUNNING || s->phase == HUNG)) suspend(s);
		else if (out && (s->phase == ASK_GNOME || s->phase >= FAILED)) { s->phase = IDLE; notice(s, IDLE); }
		if (in) entered(s);

		uint32_t now = ms();
		switch (s->phase) {
		case IDLE:
			/* a niri that came up late, or a lock that was not confirmed */
			if (now - s->tick < 2000 || have_client(s)) break;
			s->tick = now;
			if (!s->display) { if (desktop_connect(s)) suspend(s); }
			else if (s->old_light > 0 && s->heal < 3 && lid_closed() == 0) { s->heal++; suspend(s); } /* the lid is open, and the panel still dark */
			else if (s->locked && ++s->quiet > 10 && s->quiet % 3) ;   /* locked: look again, often at first. An unlock that niri was too busy for may still come through */
			else if (!(s->locked = screen_locked())) {
				if (s->heal < 3 && !vt_taken_by_person(0)) { s->heal++; suspend(s); } else { s->was_locked = 1; lock_later(); }
			} else if (s->quiet == 3) malloc_trim(0); /* what the last client needed */
			break;
		case ASK_GNOME: case FAILED: case CRASHED: case BUSY: case HUNG: {
			int c = s->clicked;
			s->clicked = 0;
			if (s->phase == HUNG && !s->display && c != 1) { /* it was already running, but never let us in */
				if (c == 2) { start(s); break; }
				if (now - s->tick < 2000) break;
				s->tick = now;
				if (desktop_connect(s)) open_desktop(s);
				else if (!desktop_unit_alive()) to(s, CRASHED, 0);
				break;
			}
			if (s->phase == HUNG && c != 1) desktop_capture(s); /* it may come back while the question is shown */
			if (s->phase == HUNG && (c == 2 || (c != 1 && s->have_full))) { s->blank_since = ms(); s->phase = RUNNING; if (!s->have_full) notice(s, RUNNING); }
			else if (s->phase == HUNG && c == 1) { RUN(8, "systemctl", "--user", "kill", "-s", "KILL", "niri-compositor.service"); desktop_disconnect(s); sound_stop(); start(s); s->was_up = 0; }
			else if (c == 2) kick_holder(s, ERRINFO_LOGOFF_BY_USER);
			else if (c == 1 && s->phase == ASK_GNOME) { to(s, STOPPING_GNOME, 25); other_desktops(1); }
			else if (c == 1) { s->anyway = s->phase == BUSY; open_desktop(s); s->anyway = 0; }
			else if (s->phase == HUNG && now - s->tick > 1000) { s->tick = now; every_second(s); }
			break;
		}
		case STOPPING_GNOME:
			if (now - s->tick < 500) break;
			s->tick = now;
			if (!other_desktops(0) && RUN(4, "systemctl", "--user", "-q", "is-active", "graphical-session.target")) start(s);
			else if ((int32_t)(now - s->deadline) > 0) to(s, FAILED, 0);
			else if ((int32_t)(now - s->deadline) > -12000 && !other_desktops(0)) RUN(8, "systemctl", "--user", "stop", "graphical-session.target");
			break;
		case STARTING:
			if (now - s->tick < 200) break;
			s->tick = now;
			if (desktop_connect(s)) {
				/* a key ring that was started just now has not seen the password yet */
				char p[sizeof s->password];
				pthread_mutex_lock(&s->who); memcpy(p, s->password, sizeof p); pthread_mutex_unlock(&s->who);
				if (*p) password_ok(p, NULL);
				explicit_bzero(p, sizeof p);
				if (have_client(s)) resume(s); else suspend(s);
			} else if ((int32_t)(now - s->deadline) > 0) failed(s);
			else if (now - s->checked > 1000) {
				/* An earlier niri may have been cleaning up when we asked for a new one: ask again. */
				s->checked = now;
				if (!desktop_unit_alive() && (s->tries++ > 1 || start_desktop())) failed(s);
			}
			break;
		case RUNNING:
			desktop_capture(s);
			cursor_tick(s);
			if (now - s->tick > 1000) { s->tick = now; every_second(s); pthread_mutex_lock(&s->who); explicit_bzero(s->password, sizeof s->password); if (s->trial && !s->have_full) s->trial = now | 1; /* no picture yet */ else if ((int32_t)(now - s->trial) > 10000) s->trial = 0; pthread_mutex_unlock(&s->who); }
			break;
		}
		if (s->display) clip_pump(s);
		if (desktop_pump(s, s->phase == RUNNING ? (s->state == 0 ? 5 : 20) : have_client(s) ? 50 : 1000) < 0) gone(s);
	}
	if (s->phase == RUNNING || s->phase == HUNG) suspend(s);
	desktop_disconnect(s);
	sound_wait(5);
	return NULL;
}

/* ---- shadow subsystem ----------------------------------------------------- */
static rdpShadowSubsystem *sub_new(void)
{
	Sub *s = calloc(1, sizeof *s);
	if (!s) return NULL;
	the_sub = s;
	s->wake = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
	s->clip_pipe = s->sock = -1; s->want_scale = 100;
	pthread_mutex_init(&s->input, NULL); pthread_mutex_init(&s->who, NULL); pthread_cond_init(&s->settled, NULL);
	s->common.Authenticate = on_login; s->common.ClientCapabilities = on_capabilities;
	s->common.ClientConnect = on_connect; s->common.ClientDisconnect = on_disconnect;
	s->common.SynchronizeEvent = on_sync; s->common.KeyboardEvent = on_key; s->common.UnicodeKeyboardEvent = on_unicode;
	s->common.MouseEvent = on_mouse; s->common.ExtendedMouseEvent = on_mouse_ext;
	return &s->common;
}
static void sub_free(rdpShadowSubsystem *sub) { free(sub); }
static int sub_init(rdpShadowSubsystem *sub)
{
	Sub *s = (Sub *)sub;
	static AUDIO_FORMAT pcm = { WAVE_FORMAT_PCM, 2, 44100, 176400, 4, 16, 0, NULL };
	if (mlock(s->password, sizeof s->password)) {}
	s->common.rdpsndFormats = &pcm; s->common.nRdpsndFormats = 1;
	s->common.captureFrameRate = 30;
	set_monitor(s, 1920, 1080);
	return 1;
}
static int sub_uninit(rdpShadowSubsystem *sub) { return 1; }
static int sub_start(rdpShadowSubsystem *sub)
{
	Sub *s = (Sub *)sub;
	s->stop = 0;
	s->running = pthread_create(&s->thread, NULL, loop, s) == 0;
	return s->running ? 1 : -1;
}
static int stop_pipe[2];
static void on_signal(int n) { char c = 0; if (write(stop_pipe[1], &c, 1)) {} }
static int sub_stop(rdpShadowSubsystem *sub)
{
	Sub *s = (Sub *)sub;
	on_signal(0); /* also when the library gives up listening: main then ends and systemd starts us again */
	if (s->running) { s->stop = 1; poke(s); pthread_join(s->thread, NULL); s->running = 0; }
	return 1;
}
static UINT32 sub_monitors(MONITOR_DEF *m, UINT32 max)
{
	MONITOR_DEF d = { 0, 0, 1919, 1079, 1 };
	if (!max) return 0;
	*m = the_sub && the_sub->common.numMonitors ? the_sub->common.monitors[0] : d;
	return 1;
}
static int sub_entry(RDP_SHADOW_ENTRY_POINTS *e)
{
	e->New = sub_new; e->Free = sub_free; e->Init = sub_init; e->Uninit = sub_uninit; e->Start = sub_start; e->Stop = sub_stop; e->EnumMonitors = sub_monitors;
	return 1;
}

int main(int argc, char **argv)
{
	const char *bind_to = NULL, *config = NULL;
	int port = 3390, o;
	while ((o = getopt(argc, argv, "p:b:c:u:t:")) != -1) {
		if (o == 'p') port = atoi(optarg);
		else if (o == 'b') bind_to = optarg;
		else if (o == 'c') config = optarg;
		else if (o == 'u') desktop_unit = optarg;
		else if (o == 't') desktop_vt = atoi(optarg);
		else { LOG("usage: niri-rdp [-p port] [-b address] [-c folder for the certificate] [-u unit that starts niri] [-t its tty]"); return 2; }
	}
	struct passwd *pw = getpwuid(getuid());
	if (!pw || !pw->pw_uid) { LOG("run this as the desktop's user"); return 1; }
	snprintf(me, sizeof me, "%s", pw->pw_name);
	if (pipe2(stop_pipe, O_CLOEXEC)) return 1;
	signal(SIGTERM, on_signal); signal(SIGINT, on_signal); signal(SIGPIPE, SIG_IGN);
	umask(077);
	keyring_ready();

	shadow_subsystem_set_entry(sub_entry);
	rdpShadowServer *server = shadow_server_new();
	if (!server) return 1;
	rdpSettings *set = server->settings;
	server->port = port;
	server->authentication = TRUE;
	server->ShowMouseCursor = TRUE;
	server->maxClientsConnected = 64;
	if (config) server->ConfigPath = strdup(config);
	if (bind_to) { char b[300]; snprintf(b, sizeof b, "bind-address,%s", bind_to); server->ipcSocket = strdup(b); }
	BOOL ok = freerdp_settings_set_bool(set, FreeRDP_TlsSecurity, TRUE) && freerdp_settings_set_bool(set, FreeRDP_NlaSecurity, FALSE)
		&& freerdp_settings_set_bool(set, FreeRDP_ExtSecurity, FALSE) && freerdp_settings_set_bool(set, FreeRDP_RdpSecurity, FALSE) && freerdp_settings_set_bool(set, FreeRDP_UseRdpSecurityLayer, FALSE)
		&& freerdp_settings_set_uint32(set, FreeRDP_ColorDepth, 32) && freerdp_settings_set_bool(set, FreeRDP_NSCodec, TRUE)
		&& freerdp_settings_set_bool(set, FreeRDP_RemoteFxCodec, TRUE) && freerdp_settings_set_bool(set, FreeRDP_SupportGraphicsPipeline, TRUE)
		&& freerdp_settings_set_bool(set, FreeRDP_GfxProgressive, TRUE) && freerdp_settings_set_bool(set, FreeRDP_GfxProgressiveV2, TRUE)
		&& freerdp_settings_set_bool(set, FreeRDP_GfxH264, TRUE) && freerdp_settings_set_bool(set, FreeRDP_GfxAVC444, TRUE) && freerdp_settings_set_bool(set, FreeRDP_GfxAVC444v2, TRUE);
	if (!ok || shadow_server_init(server) < 0) { LOG("could not start"); return 1; }
	if (shadow_server_start(server) < 0) { LOG("could not listen on port %d", port); return 1; }
	LOG("ready on port %d for %s", port, me);
	char c; while (read(stop_pipe[0], &c, 1) < 0 && errno == EINTR) {}
	LOG("stopping");
	alarm(15); /* never hang on the way out */
	shadow_server_stop(server); shadow_server_uninit(server); shadow_server_free(server);
	if (video_wait(3)) _exit(0); /* the driver would wait for the card for ever */
	return 0;
}
