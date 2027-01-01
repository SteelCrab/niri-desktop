/* H.264 from the graphics card. */
#pragma once
#include <stdint.h>

typedef struct Video Video;
typedef struct { uint8_t *data[2]; uint32_t size[2]; } Coded; /* belongs to the Video, until the next picture */

extern const int video_quality;                         /* the H.264 quantizer: 0 best, 51 worst */
Video *video_open(uint32_t w, uint32_t h, int views);   /* views: 1 for 4:2:0, 2 for 4:4:4 (AVC444v2). NULL: no such card */
int video_fits(uint32_t w, uint32_t h);                 /* is H.264 possible with this size? */
/* Codes a w x h picture of which only the rows top..bottom changed since the last call (none if equal). -1: close it, something broke. */
int video_code(Video *v, const uint8_t *bgrx, uint32_t stride, uint32_t top, uint32_t bottom, int whole, Coded *out);
void video_close(Video *v);                             /* does not wait. The card's memory is free a little later */
int video_wait(int seconds);                            /* until all is closed, before the program ends. -1: the card hangs */
