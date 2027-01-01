/* niri-rdp: shows the user's niri desktop to an RDP client (the Mac's Windows App) without GNOME.
 * See README.md. The library libfreerdp-shadow does the network side. */
#pragma once
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <freerdp/freerdp.h>
#include <freerdp/server/shadow.h>
#include <freerdp/server/cliprdr.h>
#include <winpr/collections.h>
#include <winpr/synch.h>
#include <wayland-client.h>
#include <linux/input-event-codes.h>

#define LOG(...) (fprintf(stderr, __VA_ARGS__), fputc('\n', stderr))

/* what the connected client sees */
enum phase { IDLE, ASK_GNOME, STOPPING_GNOME, STARTING, RUNNING, /* and with buttons: */ FAILED, CRASHED, BUSY, HUNG };

typedef struct {
	rdpShadowSubsystem common; /* must be first */
	pthread_t thread;
	int running, wake;         /* wake: eventfd that interrupts the main loop */
	volatile int stop;

	/* the one client that may see and touch the desktop. "who" protects this block */
	pthread_mutex_t who;
	pthread_cond_t settled;
	rdpShadowClient *holder;
	int sock;                  /* a duplicate of its socket */
	struct { rdpShadowClient *c; CliprdrServerContext *clip; } clips[8];
	CliprdrServerContext *clip; /* the holder's, once its clipboard is up */
	int entered, left;         /* messages to the main loop */
	uint32_t want_w, want_h, want_scale;
	uint32_t own_w, own_h;     /* what the client itself asked for; "want" may be the size chosen in the settings app */
	rdpShadowClient *sent_away; /* we end this one's connection */
	uint32_t trial;            /* since when it has to cope with that other size. 0: no such size, or it copes */
	char password[512];        /* kept only until the desktop is up, for the key ring */

	/* main loop */
	enum phase phase;
	uint32_t deadline, tick, checked, shown_at, key_at;
	int tries, again, anyway, was_up; /* was_up: niri already ran before we asked for it */
	int old_vt, old_light, lid_closed;
	int locked, was_locked;    /* the lock is confirmed; we asked for it since niri was last shown */
	uint32_t vt_back, vt_back_since;
	int vt_away, heal, quiet;
	struct { int x, y, w, h; } yes, no;
	volatile int clicked;      /* 1 yes, 2 no */

	/* niri */
	struct wl_display *display;
	struct wl_registry *registry;
	struct wl_shm *shm;
	struct wl_seat *seat;
	struct wl_pointer *seat_pointer;
	struct wl_output *output;
	uint32_t output_name;
	char output_id[64], niri_socket[256];
	int32_t mode_w, mode_h;
	struct zwp_virtual_keyboard_manager_v1 *keyboards;
	struct zwlr_virtual_pointer_manager_v1 *pointers;
	struct ext_output_image_capture_source_manager_v1 *sources;
	struct ext_image_copy_capture_manager_v1 *copier;
	struct ext_data_control_manager_v1 *clipboards;

	/* one picture at a time */
	struct ext_image_copy_capture_session_v1 *pictures;
	struct ext_image_copy_capture_frame_v1 *frame;
	struct wl_buffer *buffer;
	uint8_t *data;
	size_t size;
	uint32_t format, w, h, stride;
	uint32_t want_format, want_w_px, want_h_px;
	int agreed;                /* 1 niri told what kind of picture it makes, -1 it ended the session */
	int state;                 /* 0 idle, 1 asked, 2 ready, 3 failed */
	uint32_t last_frame, blank_since;
	RECTANGLE_16 damage[32];
	int n_damage, have_full;

	/* cursor shape */
	struct ext_image_copy_capture_cursor_session_v1 *cursor;
	struct ext_image_copy_capture_session_v1 *cursor_session;
	struct ext_image_copy_capture_frame_v1 *cursor_frame;
	struct wl_buffer *cursor_buffer;
	uint8_t *cursor_data, *cursor_last;
	uint32_t cursor_w, cursor_h, cursor_bw, cursor_bh, cursor_format, cursor_bformat;
	int32_t cursor_x, cursor_y;
	int cursor_have;

	/* clipboard (main loop only, except clip_*, which "who" protects) */
	struct ext_data_control_device_v1 *clip_device;
	struct ext_data_control_offer_v1 *clip_offer;
	struct ext_data_control_source_v1 *clip_source;
	int offer_text, offer_ours, offer_secret, clip_pipe;
	char *clip_reading; size_t clip_reading_len;
	char *clip_out; size_t clip_out_len;  /* copied in niri, for the Mac */
	char *clip_in; size_t clip_in_len;    /* copied on the Mac, for niri */
	int clip_in_new;

	/* input. Client threads and the main loop use these under "input" */
	pthread_mutex_t input;
	struct zwp_virtual_keyboard_v1 *keyboard;
	struct zwlr_virtual_pointer_v1 *pointer;
	uint8_t down[KEY_CNT / 8 + 1], buttons;
	volatile uint32_t touched; /* when a key or a button was last pressed */
	volatile int fast;         /* the client gets H.264 from the graphics card */
	volatile uint32_t asked;   /* since when it has not confirmed any of that. 0: it has */
} Sub;

/* main.c */
uint32_t ms(void);
void poke(Sub *s);
void show(Sub *s);                                      /* send the surface to the client */
BOOL put(Sub *s, const uint8_t *data, uint32_t format, uint32_t stride, RECTANGLE_16 r, int flip); /* copy into the surface */
BOOL set_size(Sub *s, uint32_t w, uint32_t h);
void kick(Sub *s, rdpShadowClient *c, int sock, uint32_t why);
void post_to_holder(Sub *s, uint32_t type, SHADOW_MSG_OUT *m);
void read_shared(const char *name, char text[16]);      /* small files shared with the settings app. No file: "" */
void write_shared(const char *name, const char *text);

/* pictures.c */
void pictures_start(Sub *s, rdpShadowClient *c);
int pictures_stop(rdpShadowClient *c, int by_itself);    /* 1: H.264 was still on trial with it */
void pictures_changed(const rdpShadowSurface *f, const RECTANGLE_16 *r);

/* desktop.c */
int desktop_connect(Sub *s);                            /* 1 when niri is there and has a screen */
void desktop_disconnect(Sub *s);
int desktop_pump(Sub *s, int timeout);                  /* waits for niri, poke() or timeout; -1 when niri is gone */
void desktop_capture(Sub *s);
void desktop_drop_frame(Sub *s);
void cursor_tick(Sub *s);
void cursor_send(Sub *s);
int is_holder(Sub *s, rdpShadowClient *c);
void release_all(Sub *s);
BOOL on_sync(rdpShadowSubsystem *, rdpShadowClient *, UINT32);
BOOL on_key(rdpShadowSubsystem *, rdpShadowClient *, UINT16, UINT8);
BOOL on_unicode(rdpShadowSubsystem *, rdpShadowClient *, UINT16, UINT16);
BOOL on_mouse(rdpShadowSubsystem *, rdpShadowClient *, UINT16, UINT16, UINT16);
BOOL on_mouse_ext(rdpShadowSubsystem *, rdpShadowClient *, UINT16, UINT16, UINT16);

/* session.c */
extern const char *desktop_unit;
extern unsigned desktop_vt;
int run(int seconds, char *out, size_t outlen, const char *const *argv); /* exit code, or -1 */
#define RUN(seconds, ...) run(seconds, NULL, 0, (const char *const[]){ __VA_ARGS__, NULL })
#define RUN_OUT(seconds, buf, ...) run(seconds, buf, sizeof buf, (const char *const[]){ __VA_ARGS__, NULL })
int other_desktops(int terminate);                      /* how many graphical logins of this user exist besides ours */
int start_desktop(void);
int desktop_unit_alive(void);
void keyring_ready(void);
int current_vt(void);
int vt_in_use(unsigned vt);
int lid_closed(void);                                   /* -1: nobody could tell */
int switch_vt(unsigned vt);
int vt_taken_by_person(int only_others);
void panel_light(Sub *s, int off);
int panel_dark(void);
int screen_locked(void);
int lock_screen(void);                                  /* 0 when it is locked for sure */
void lock_later(void);
void unlock_screen(void);

/* notice.c, sound.c, clipboard.c */
void notice(Sub *s, enum phase kind);
void sound_start(Sub *s);
void sound_stop(void);
void sound_wait(int seconds);
void clip_client_start(Sub *s, rdpShadowClient *c);
void clip_client_stop(Sub *s, rdpShadowClient *c);
void clip_niri_start(Sub *s);
void clip_niri_stop(Sub *s);
void clip_pump(Sub *s);
