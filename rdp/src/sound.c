/* What niri's programs play goes to the Mac: while connected, the default output is a silent
 * one of ours, and what arrives there is sent on. */
#include "niri-rdp.h"
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pulse/simple.h>
#include <pulse/error.h>

#define FRAMES 882 /* 20 ms */
/* The threads are never waited for: a sound server that hangs must not keep niri from being locked. */
static pthread_mutex_t one = PTHREAD_MUTEX_INITIALIZER; /* one of them works at a time */
static atomic_uint current;                             /* number of the one that should run */
static int playing;
struct job { Sub *s; unsigned number; };
static AUDIO_FORMAT pcm = { WAVE_FORMAT_PCM, 2, 44100, 176400, 4, 16, 0, NULL };

static void sample_free(UINT32 id, SHADOW_MSG_OUT *m) { free(((SHADOW_MSG_OUT_AUDIO_OUT_SAMPLES *)m)->buf); free(m); }

static void listen_loop(struct job *j)
{
	pa_sample_spec spec = { PA_SAMPLE_S16LE, 44100, 2 };
	pa_buffer_attr small = { FRAMES * 4 * 4, -1, -1, -1, FRAMES * 4 };
	int e = 0, quiet = 0;
	pa_simple *p = pa_simple_new(NULL, "niri-rdp", PA_STREAM_RECORD, "niri_rdp.monitor", "sound for the Mac", &spec, NULL, &small, &e);
	if (!p) { LOG("no sound: %s", pa_strerror(e)); return; }
	while (current == j->number) {
		int16_t *b = malloc(FRAMES * 4);
		if (!b || pa_simple_read(p, b, FRAMES * 4, &e) < 0) { free(b); break; }
		int silent = 1;
		for (int i = 0; i < FRAMES * 2 && silent; i++) silent = b[i] == 0;
		quiet = silent ? quiet + 1 : 0;
		SHADOW_MSG_OUT_AUDIO_OUT_SAMPLES *m = quiet > 25 ? NULL : calloc(1, sizeof *m); /* half a second of silence is enough */
		if (!m) { free(b); continue; }
		m->common.Free = sample_free; m->audio_format = &pcm; m->buf = b; m->nFrames = FRAMES; m->wTimestamp = ms() & 0xffff;
		post_to_holder(j->s, SHADOW_MSG_OUT_AUDIO_OUT_SAMPLES_ID, &m->common);
	}
	pa_simple_free(p);
}

/* Everything slow happens here, so that the picture does not wait for the sound. */
static void *sound_thread(void *arg)
{
	struct job *j = arg;
	char before[256], module[32] = "";
	pthread_mutex_lock(&one);
	if (current == j->number) {
		RUN_OUT(4, before, "pactl", "get-default-sink");
		before[strcspn(before, "\n")] = 0;
		if (!strcmp(before, "niri_rdp")) before[0] = 0; /* left over from a crash */
		if (RUN(4, "pactl", "get-sink-volume", "niri_rdp"))
			RUN_OUT(4, module, "pactl", "load-module", "module-null-sink", "sink_name=niri_rdp", "sink_properties=device.description=Mac");
		module[strcspn(module, "\n")] = 0;
		RUN(4, "pactl", "set-default-sink", "niri_rdp");
		listen_loop(j);
		if (before[0]) RUN(4, "pactl", "set-default-sink", before);
		if (module[0]) RUN(4, "pactl", "unload-module", module);
	}
	pthread_mutex_unlock(&one);
	free(j);
	return NULL;
}

void sound_start(Sub *s)
{
	pthread_t t;
	struct job *j;
	if (playing || !(j = malloc(sizeof *j))) return;
	j->s = s; j->number = ++current;
	if (pthread_create(&t, NULL, sound_thread, j)) { free(j); return; }
	pthread_detach(t);
	playing = 1;
}
void sound_stop(void) { playing = 0; ++current; }
/* On the way out: give the last one time to put the sound settings back. */
void sound_wait(int seconds)
{
	struct timespec until;
	clock_gettime(CLOCK_REALTIME, &until); until.tv_sec += seconds;
	if (pthread_mutex_timedlock(&one, &until) == 0) pthread_mutex_unlock(&one);
}
