/* H.264 from an NVIDIA card. The driver's libraries are opened only when a client comes, so that this program also
 * runs where there are none. After any error the caller goes on with the processor. */
#include "video.h"
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <ffnvcodec/dynlink_cuda.h>
#include <ffnvcodec/nvEncodeAPI.h>

#define LOG(...) (fprintf(stderr, __VA_ARGS__), fputc('\n', stderr))

static const char kernel[] =
#include "yuv.ptx.h"
;

#define CUDA(X) X(cuInit, cuInit) X(cuDeviceGet, cuDeviceGet) X(cuCtxCreate, cuCtxCreate_v2) X(cuCtxDestroy, cuCtxDestroy_v2) \
	X(cuCtxPushCurrent, cuCtxPushCurrent_v2) X(cuCtxPopCurrent, cuCtxPopCurrent_v2) X(cuModuleLoadData, cuModuleLoadData) \
	X(cuModuleGetFunction, cuModuleGetFunction) X(cuMemAlloc, cuMemAlloc_v2) X(cuMemFree, cuMemFree_v2) \
	X(cuMemcpyHtoDAsync, cuMemcpyHtoDAsync_v2) X(cuLaunchKernel, cuLaunchKernel) X(cuStreamCreate, cuStreamCreate) \
	X(cuStreamDestroy, cuStreamDestroy_v2) X(cuStreamSynchronize, cuStreamSynchronize)
static struct {
	pthread_mutex_t lock;
	void *cuda, *enc;
#define X(name, real) t##real *name;
	CUDA(X)
#undef X
	CUresult (*alloc_host)(void **, size_t);
	CUresult (*free_host)(void *);
	NV_ENCODE_API_FUNCTION_LIST api;
	CUcontext context;
	CUfunction views;
	int users, dead;
} gpu = { .lock = PTHREAD_MUTEX_INITIALIZER };

struct Video {
	uint32_t w, h, W, H, pitch;          /* W, H: rounded up to what H.264 and the 4:4:4 views need */
	int views;
	/* A thread of its own talks to the card. So a card that hangs stops neither the capture nor the other clients. */
	pthread_mutex_t lock;
	pthread_cond_t turn;
	int busy, left, late, result;        /* busy: the thread has work. left: nobody waits any more, it cleans up and ends. late: it was given up */
	uint32_t top, bottom;                /* the work: these rows of "host" are new */
	int whole, next;                     /* next: the coming picture can build on one before it */
	int second;                          /* there is a second view to build on */
	CUstream stream;
	CUdeviceptr src, view[2];
	uint8_t *host;
	void *session;
	NV_ENC_REGISTERED_PTR input[2];
	NV_ENC_OUTPUT_PTR output[2];
	uint8_t *data[2]; size_t room[2]; uint32_t size[2];
};

static int failed(const char *what, int code) { LOG("graphics card: %s failed (%d)", what, code); return -1; }
#define CU(call) do { int e_ = gpu.call; if (e_) { r = failed(#call, e_); goto out; } } while (0)
#define NV(call) do { int e_ = gpu.api.call; if (e_) { r = failed(#call, e_); goto out; } } while (0)

static int load(void)
{
	int r = 0;
	NVENCSTATUS (*newest)(uint32_t *), (*create)(NV_ENCODE_API_FUNCTION_LIST *);
	uint32_t version = 0;
	if (gpu.cuda) return 0;
	setenv("CUDA_CACHE_DISABLE", "1", 0); /* no files in the user's home for one small program */
	gpu.cuda = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
	gpu.enc = dlopen("libnvidia-encode.so.1", RTLD_NOW | RTLD_LOCAL);
	if (!gpu.cuda || !gpu.enc) { gpu.dead = 1; return -1; }
#define X(name, real) if (!(gpu.name = (void *)dlsym(gpu.cuda, #real))) { gpu.dead = 1; return failed(#real, 0); }
	CUDA(X)
#undef X
	gpu.alloc_host = dlsym(gpu.cuda, "cuMemAllocHost_v2"); gpu.free_host = dlsym(gpu.cuda, "cuMemFreeHost");
	newest = dlsym(gpu.enc, "NvEncodeAPIGetMaxSupportedVersion"); create = dlsym(gpu.enc, "NvEncodeAPICreateInstance");
	if (!gpu.alloc_host || !gpu.free_host || !newest || !create || newest(&version) || version < (NVENCAPI_MAJOR_VERSION << 4 | NVENCAPI_MINOR_VERSION)) { gpu.dead = 1; return failed("the driver is too old", version); }
	gpu.api.version = NV_ENCODE_API_FUNCTION_LIST_VER;
	if (create(&gpu.api)) { gpu.dead = 1; return failed("create", 0); }
	CU(cuInit(0));
	return 0;
out:
	gpu.dead = 1;
	return r;
}
/* The context takes card memory and keeps the card awake, so it is only there while somebody uses it. */
static int take(void)
{
	int r = 0;
	CUdevice d;
	CUmodule m;
	pthread_mutex_lock(&gpu.lock);
	if (gpu.dead || load()) r = -1;
	else if (!gpu.context) {
		CU(cuDeviceGet(&d, 0));
		CU(cuCtxCreate(&gpu.context, CU_CTX_SCHED_BLOCKING_SYNC, d)); /* waiting must not burn a processor */
		CU(cuModuleLoadData(&m, kernel));
		CU(cuModuleGetFunction(&gpu.views, m, "views"));
		CU(cuCtxPopCurrent(NULL));
	}
out:
	if (!r) gpu.users++;
	else if (gpu.context && !gpu.users) { gpu.cuCtxDestroy(gpu.context); gpu.context = NULL; }
	pthread_mutex_unlock(&gpu.lock);
	return r;
}
static void give_back(void)
{
	pthread_mutex_lock(&gpu.lock);
	if (!--gpu.users) { gpu.cuCtxDestroy(gpu.context); gpu.context = NULL; }
	pthread_mutex_unlock(&gpu.lock);
}
int video_wait(int seconds)
{
	int users = 1;
	for (int i = 0; users && i < seconds * 20; i++) {
		if (i) usleep(50000);
		if (pthread_mutex_trylock(&gpu.lock)) continue;
		users = gpu.users;
		pthread_mutex_unlock(&gpu.lock);
	}
	return users ? -1 : 0;
}

const int video_quality = 22;

static int session(Video *v)
{
	int r = 0;
	const GUID preset = NV_ENC_PRESET_P2_GUID; /* the slower ones made screen contents hardly smaller */
	const NV_ENC_TUNING_INFO tune = NV_ENC_TUNING_INFO_LOW_LATENCY;
	NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS o = { .version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER, .deviceType = NV_ENC_DEVICE_TYPE_CUDA, .device = gpu.context, .apiVersion = NVENCAPI_VERSION };
	NV_ENC_INITIALIZE_PARAMS *i = calloc(1, sizeof *i);
	NV_ENC_PRESET_CONFIG *p = calloc(1, sizeof *p);
	if (!i || !p) { r = -1; goto out; }
	NV(nvEncOpenEncodeSessionEx(&o, &v->session));
	p->version = NV_ENC_PRESET_CONFIG_VER; p->presetCfg.version = NV_ENC_CONFIG_VER;
	NV(nvEncGetEncodePresetConfigEx(v->session, NV_ENC_CODEC_H264_GUID, preset, tune, p));
	NV_ENC_CONFIG *c = &p->presetCfg;
	NV_ENC_CONFIG_H264 *h = &c->encodeCodecConfig.h264Config;
	c->profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
	c->gopLength = NVENC_INFINITE_GOPLENGTH; c->frameIntervalP = 1; /* whole pictures only when asked for, and none that wait for a later one */
	c->rcParams.rateControlMode = NV_ENC_PARAMS_RC_CONSTQP; /* a desktop that stands still must be sharp at once */
	c->rcParams.constQP = (NV_ENC_QP){ video_quality, video_quality, video_quality };
	c->rcParams.enableAQ = 0; c->rcParams.enableTemporalAQ = 0; c->rcParams.enableLookahead = 0;
	c->rcParams.multiPass = NV_ENC_TWO_PASS_QUARTER_RESOLUTION; /* finds where text went when it is scrolled: up to nine times less to send */
	c->rcParams.zeroReorderDelay = 1;
	h->idrPeriod = NVENC_INFINITE_GOPLENGTH; h->repeatSPSPPS = 1; h->chromaFormatIDC = 1; h->outputAUD = 0; h->sliceMode = 3; h->sliceModeData = 1;
	h->level = NV_ENC_LEVEL_H264_52;
	h->enableLTR = v->views == 2; h->ltrNumFrames = v->views == 2; h->ltrTrustMode = 0; h->maxNumRefFrames = v->views; h->numRefL0 = NV_ENC_NUM_REF_FRAMES_1;
	h->h264VUIParameters = (NV_ENC_CONFIG_H264_VUI_PARAMETERS){ .videoSignalTypePresentFlag = 1, .videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED, .videoFullRangeFlag = 1, .colourDescriptionPresentFlag = 1,
		.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709, .transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709, .colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709,
		.bitstreamRestrictionFlag = 1 }; /* says that no picture is held back. Without it the Mac waits for some */
	*i = (NV_ENC_INITIALIZE_PARAMS){ .version = NV_ENC_INITIALIZE_PARAMS_VER, .encodeGUID = NV_ENC_CODEC_H264_GUID, .presetGUID = preset, .tuningInfo = tune,
		.encodeWidth = v->W, .encodeHeight = v->H, .darWidth = v->W, .darHeight = v->H, .maxEncodeWidth = v->W, .maxEncodeHeight = v->H, .frameRateNum = 60, .frameRateDen = 1, .enablePTD = 1, .encodeConfig = c };
	NV(nvEncInitializeEncoder(v->session, i));
	for (int k = 0; k < v->views; k++) {
		NV_ENC_REGISTER_RESOURCE reg = { .version = NV_ENC_REGISTER_RESOURCE_VER, .resourceType = NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR, .width = v->W, .height = v->H, .pitch = v->pitch,
			.resourceToRegister = (void *)v->view[k], .bufferFormat = NV_ENC_BUFFER_FORMAT_NV12, .bufferUsage = NV_ENC_INPUT_IMAGE };
		NV(nvEncRegisterResource(v->session, &reg));
		v->input[k] = reg.registeredResource;
		NV_ENC_CREATE_BITSTREAM_BUFFER b = { .version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER };
		NV(nvEncCreateBitstreamBuffer(v->session, &b));
		v->output[k] = b.bitstreamBuffer;
	}
out:
	free(i); free(p);
	return r;
}

static int code(Video *v, int k, int whole)
{
	int r = 0;
	NV_ENC_MAP_INPUT_RESOURCE m = { .version = NV_ENC_MAP_INPUT_RESOURCE_VER, .registeredResource = v->input[k] };
	NV_ENC_PIC_PARAMS *p = calloc(1, sizeof *p);
	if (!p) return -1;
	NV(nvEncMapInputResource(v->session, &m));
	p->version = NV_ENC_PIC_PARAMS_VER; p->inputWidth = v->W; p->inputHeight = v->H; p->inputPitch = v->pitch;
	p->inputBuffer = m.mappedResource; p->bufferFmt = m.mappedBufferFmt; p->outputBitstream = v->output[k]; p->pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
	if (whole && !k) p->encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
	if (v->views == 2) {
		/* Each view is described by what changed since the same view before: the first one is the "long-term" picture, the
		 * second one the last "short-term" one (a bitmap of 0). Two long-term pictures are smaller to write here, but what
		 * the card then sends is not proper H.264 and a strict decoder refuses it. */
		NV_ENC_PIC_PARAMS_H264 *h = &p->codecPicParams.h264PicParams;
		if (whole && !k) v->second = 0;
		h->ltrMarkFrame = !k;
		h->ltrUseFrames = k || !whole;
		h->ltrUseFrameBitmap = h->ltrUseFrames && !(k && v->second);
		if (k) v->second = 1;
	}
	NV(nvEncEncodePicture(v->session, p));
	NV_ENC_LOCK_BITSTREAM l = { .version = NV_ENC_LOCK_BITSTREAM_VER, .outputBitstream = v->output[k] };
	NV(nvEncLockBitstream(v->session, &l));
	if (l.bitstreamSizeInBytes > v->room[k]) {
		free(v->data[k]);
		v->room[k] = l.bitstreamSizeInBytes * 3 / 2;
		if (!(v->data[k] = malloc(v->room[k]))) v->room[k] = 0;
	}
	if (v->room[k]) memcpy(v->data[k], l.bitstreamBufferPtr, l.bitstreamSizeInBytes); else r = -1;
	NV(nvEncUnlockBitstream(v->session, v->output[k]));
	v->size[k] = l.bitstreamSizeInBytes;
	if (!v->size[k]) r = failed("no picture came out", 0);
out:
	if (m.mappedResource) gpu.api.nvEncUnmapInputResource(v->session, m.mappedResource);
	free(p);
	return r;
}

static int picture(Video *v)
{
	int r = 0;
	uint32_t row = v->w * 4, top = v->top, bottom = v->bottom;
	int whole = v->whole || !v->next;
	if (top < bottom) { /* else the same picture once more */
		uint32_t rows = (bottom == v->h ? v->H : bottom) - top;
		void *args[] = { &v->src, &row, &v->w, &v->h, &v->view[0], &v->view[1], &v->pitch, &v->W, &v->H, &top };
		CU(cuMemcpyHtoDAsync(v->src + (size_t)top * row, v->host + (size_t)top * row, (size_t)(bottom - top) * row, v->stream));
		CU(cuLaunchKernel(gpu.views, (v->W / 4 + 31) / 32, (rows / 2 + 7) / 8, 1, 32, 8, 1, 0, v->stream, args, NULL));
		CU(cuStreamSynchronize(v->stream));
	}
	v->next = 0;
	for (int k = 0; k < v->views; k++) if (code(v, k, whole)) { r = -1; goto out; }
	v->next = 1;
out:
	return r;
}
/* One session begins or ends at a time: the driver (580) has a race there. It crashes or never comes back. Not gpu.lock: the next
 * one must be able to take the context while the last one ends, or the context goes and has to be made anew. */
static pthread_mutex_t sessions = PTHREAD_MUTEX_INITIALIZER;
static int begin(Video *v)
{
	int r = 0;
	CU(cuCtxPushCurrent(gpu.context)); /* for the life of this thread */
	CU(cuStreamCreate(&v->stream, CU_STREAM_NON_BLOCKING));
	CU(alloc_host((void **)&v->host, (size_t)v->w * 4 * v->h));
	CU(cuMemAlloc(&v->src, (size_t)v->w * 4 * v->h));
	for (int k = 0; k < v->views; k++) CU(cuMemAlloc(&v->view[k], (size_t)v->pitch * v->H * 3 / 2));
	pthread_mutex_lock(&sessions); r = session(v); pthread_mutex_unlock(&sessions);
out:
	return r;
}
static void finish(Video *v)
{
	if (v->session) {
		for (int k = 0; k < 2; k++) {
			if (v->input[k]) gpu.api.nvEncUnregisterResource(v->session, v->input[k]);
			if (v->output[k]) gpu.api.nvEncDestroyBitstreamBuffer(v->session, v->output[k]);
		}
		pthread_mutex_lock(&sessions); gpu.api.nvEncDestroyEncoder(v->session); pthread_mutex_unlock(&sessions);
	}
	if (v->stream) gpu.cuStreamDestroy(v->stream);
	if (v->host) gpu.free_host(v->host);
	if (v->src) gpu.cuMemFree(v->src);
	for (int k = 0; k < 2; k++) if (v->view[k]) gpu.cuMemFree(v->view[k]);
	gpu.cuCtxPopCurrent(NULL);
}
static void *work(void *arg)
{
	Video *v = arg;
	int mine = !take(), r = mine ? begin(v) : -1;
	pthread_mutex_lock(&v->lock);
	for (;;) {
		v->result = r; v->busy = 0;
		if (v->late) { int hung = 2; v->late = 0; if (__atomic_compare_exchange_n(&gpu.dead, &hung, 0, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED)) LOG("graphics card: it did answer, only late. The next client may use it again"); }
		pthread_cond_signal(&v->turn);
		while (!v->busy && !v->left) pthread_cond_wait(&v->turn, &v->lock);
		if (v->left) break;
		pthread_mutex_unlock(&v->lock);
		if (!r) r = picture(v);
		pthread_mutex_lock(&v->lock);
	}
	pthread_mutex_unlock(&v->lock);
	if (mine) { finish(v); give_back(); }
	for (int k = 0; k < 2; k++) free(v->data[k]);
	pthread_cond_destroy(&v->turn); pthread_mutex_destroy(&v->lock);
	free(v);
	return NULL;
}

/* ---- the other side: called by the client's thread ------------------------------------------- */
static int wait_for(Video *v, int seconds)
{
	struct timespec until;
	int e = 0;
	clock_gettime(CLOCK_MONOTONIC, &until); until.tv_sec += seconds;
	pthread_mutex_lock(&v->lock);
	while (v->busy && !e) e = pthread_cond_timedwait(&v->turn, &v->lock, &until);
	int late = v->busy, r = late ? -1 : v->result, fine = 0;
	if (late) { v->late = 1; __atomic_compare_exchange_n(&gpu.dead, &fine, 2, 0, __ATOMIC_RELAXED, __ATOMIC_RELAXED); }
	pthread_mutex_unlock(&v->lock);
	if (late) { LOG("graphics card: no answer within %d seconds. It is not used until it does", seconds); }
	return r;
}
int video_fits(uint32_t w, uint32_t h) { return w >= 160 && h >= 64 && w <= 4096 && h <= 2304 && ((w + 31) / 32 * 2) * ((h + 15) / 16) <= 34560; } /* what this card and a Mac can do */
Video *video_open(uint32_t w, uint32_t h, int views)
{
	pthread_t t;
	pthread_attr_t alone;
	pthread_condattr_t steady;
	if (!video_fits(w, h) || __atomic_load_n(&gpu.dead, __ATOMIC_RELAXED)) return NULL;
	Video *v = calloc(1, sizeof *v);
	if (!v) return NULL;
	/* 32: half of the second view must begin at a whole block of 16 */
	v->w = w; v->h = h; v->W = (w + 31) & ~31u; v->H = (h + 15) & ~15u; v->pitch = (v->W + 255) & ~255u; v->views = views;
	v->busy = 1;
	pthread_condattr_init(&steady); pthread_condattr_setclock(&steady, CLOCK_MONOTONIC);
	pthread_mutex_init(&v->lock, NULL); pthread_cond_init(&v->turn, &steady);
	pthread_condattr_destroy(&steady);
	pthread_attr_init(&alone); pthread_attr_setdetachstate(&alone, PTHREAD_CREATE_DETACHED);
	int e = pthread_create(&t, &alone, work, v);
	pthread_attr_destroy(&alone);
	if (e) { free(v); return NULL; }
	if (wait_for(v, 4)) { video_close(v); return NULL; }
	return v;
}
void video_close(Video *v)
{
	if (!v) return;
	pthread_mutex_lock(&v->lock);
	v->left = 1;
	pthread_cond_signal(&v->turn);
	pthread_mutex_unlock(&v->lock);
}
int video_code(Video *v, const uint8_t *bgrx, uint32_t stride, uint32_t top, uint32_t bottom, int whole, Coded *out)
{
	const size_t row = (size_t)v->w * 4;
	if (whole || !v->next) { top = 0; bottom = v->h; } /* the thread waits now, so "next" stands still */
	top &= ~1u; if (bottom > v->h) bottom = v->h; else if (bottom < v->h) bottom = (bottom + 1) & ~1u;
	for (uint32_t y = top; y < bottom; y++) memcpy(v->host + y * row, bgrx + (size_t)y * stride, row);
	pthread_mutex_lock(&v->lock);
	v->top = top; v->bottom = bottom; v->whole = whole; v->busy = 1;
	pthread_cond_signal(&v->turn);
	pthread_mutex_unlock(&v->lock);
	if (wait_for(v, 1)) return -1;
	for (int k = 0; k < v->views; k++) { out->data[k] = v->data[k]; out->size[k] = v->size[k]; }
	return 0;
}
