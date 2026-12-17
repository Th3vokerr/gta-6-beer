// 34fb51b8a0312e82, compute: the temporal GI resolve with its history floor on, read in place of
// `34fb51b8a0312e82.compute.direct.dxil` unless `BEER_GI_STEADY=0`. The same source, compiled with the floor's define:
// where the last frame reprojects onto a surface at least eight frames of it are kept, and a pixel
// with next to no history is averaged with its neighbours (no grain in the shadow beside vehicles).
#define STEADY_FRAMES 8
#include "34fb51b8a0312e82.compute.direct.hlsl"
