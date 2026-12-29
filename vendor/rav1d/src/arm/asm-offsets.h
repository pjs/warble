/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (C) The Warble Contributors
 *
 * Where the assembler code of rav1d 1.1.0 for ARM finds the fields of `Dav1dFilmGrainData` and `AsmRefMvsFrame`, in bytes.
 * Both structs are `repr(C)`. The published crate has the code but not this file. */

#ifndef WARBLE_ASM_OFFSETS_H
#define WARBLE_ASM_OFFSETS_H

#define FGD_SEED 0
#define FGD_SCALING_SHIFT 88
#define FGD_AR_COEFF_LAG 92
#define FGD_AR_COEFFS_Y 96
#define FGD_AR_COEFFS_UV 120
#define FGD_AR_COEFF_SHIFT 176
#define FGD_GRAIN_SCALE_SHIFT 184
#define FGD_UV_MULT 188
#define FGD_UV_LUMA_MULT 196
#define FGD_UV_OFFSET 204
#define FGD_CLIP_TO_RESTRICTED_RANGE 216

#ifdef __aarch64__
#define RMVSF_IW8 16
#define RMVSF_IH8 20
#define RMVSF_MFMV_REF 53
#define RMVSF_MFMV_REF2CUR 56
#define RMVSF_MFMV_REF2REF 68
#define RMVSF_N_MFMVS 152
#define RMVSF_RP_REF 168
#define RMVSF_RP_PROJ 176
#define RMVSF_RP_STRIDE 184
#define RMVSF_N_TILE_THREADS 200
#endif

#endif
