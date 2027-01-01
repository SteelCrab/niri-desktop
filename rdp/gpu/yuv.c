/* Turns the desktop's picture (BGRX) into what H.264 takes. Runs on the graphics card, one call for 4x2 pixels.
 * Colours: BT.709, full range, with the whole-number formulas of [MS-RDPEGFX] 3.3.8.3.1.
 * Views for 4:4:4 (version 2): [MS-RDPEGFX] 3.3.8.3.3. Both are NV12: a plane of Y, then one of U and V in turns.
 * build.sh makes src/yuv.ptx.h from this. That file is kept too, so that building the server needs no clang. */
typedef unsigned char u8;
typedef unsigned int u32;
#define REG(n) __nvvm_read_ptx_sreg_##n()

static inline __attribute__((always_inline)) void yuv(const u8 *p, int *y, int *u, int *v)
{
	int b = p[0], g = p[1], r = p[2];
	*y = (54 * r + 183 * g + 18 * b) >> 8;
	*u = ((-29 * r - 99 * g + 128 * b) >> 8) + 128;
	*v = ((128 * r - 116 * g - 12 * b) >> 8) + 128;
}

/* src: w x h pixels. luma, chroma: W x H (rounded up to 16, the border is repeated), rows of `pitch` bytes.
 * top: first row, even. chroma = 0: only 4:2:0 is wanted. */
__attribute__((nvptx_kernel)) void views(const u8 *src, u32 stride, u32 w, u32 h, u8 *luma, u8 *chroma, u32 pitch, u32 W, u32 H, u32 top)
{
	u32 x = (REG(ctaid_x) * REG(ntid_x) + REG(tid_x)) * 4, y = top + (REG(ctaid_y) * REG(ntid_y) + REG(tid_y)) * 2;
	if (x >= W || y >= H) return;
	int Y[2][4], U[2][4], V[2][4];
	for (u32 j = 0; j < 2; j++) {
		const u8 *row = src + (unsigned long)(y + j < h ? y + j : h - 1) * stride;
		for (u32 i = 0; i < 4; i++) yuv(row + (x + i < w ? x + i : w - 1) * 4, &Y[j][i], &U[j][i], &V[j][i]);
	}
	for (u32 j = 0; j < 2; j++) *(u32 *)(luma + (unsigned long)(y + j) * pitch + x) = Y[j][0] | Y[j][1] << 8 | Y[j][2] << 16 | Y[j][3] << 24;
	int u0 = (U[0][0] + U[0][1] + U[1][0] + U[1][1]) >> 2, v0 = (V[0][0] + V[0][1] + V[1][0] + V[1][1]) >> 2;
	int u1 = (U[0][2] + U[0][3] + U[1][2] + U[1][3]) >> 2, v1 = (V[0][2] + V[0][3] + V[1][2] + V[1][3]) >> 2;
	*(u32 *)(luma + (unsigned long)(H + y / 2) * pitch + x) = u0 | v0 << 8 | u1 << 16 | v1 << 24;
	if (!chroma) return;
	/* what the first view leaves out: every second column in Y; of the other columns every second row in U and V */
	for (u32 j = 0; j < 2; j++) {
		u8 *row = chroma + (unsigned long)(y + j) * pitch + x / 2;
		*(unsigned short *)row = U[j][1] | U[j][3] << 8;
		*(unsigned short *)(row + W / 2) = V[j][1] | V[j][3] << 8;
	}
	u8 *row = chroma + (unsigned long)(H + y / 2) * pitch + x / 2;
	*(unsigned short *)row = U[1][0] | U[1][2] << 8;
	*(unsigned short *)(row + W / 2) = V[1][0] | V[1][2] << 8;
}
