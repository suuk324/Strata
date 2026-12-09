/*
 * Strata (叠境) Stage 4 Native NVENC Zero-Copy D3D11 Shim (nvEncodeAPI 12.0 ABI)
 * - Dynamically loads `nvEncodeAPI64.dll` at runtime (zero static link; safe on Intel/AMD PCs).
 * - Unlocks true 10-bit P010 HDR10 (HEVC Main10 + BT.2020 PQ VUI), true YUV 4:4:4 (HEVC FREXT /
 *   H.264 High 4:4:4 via direct zero-copy ARGB BGRA input), and Reference Frame Invalidation (RFI).
 */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <d3d11.h>
#include "nvEncodeAPI.h"

typedef NVENCSTATUS (NVENCAPI* PFN_NvEncodeAPICreateInstance)(NV_ENCODE_API_FUNCTION_LIST*);

typedef struct NvencShimCaps {
    int available;
    int supports_hevc_10bit;
    int supports_hevc_444;
    int supports_h264_444;
    int supports_rfi;
} NvencShimCaps;

typedef struct NvencShimConfig {
    uint32_t codec;        /* 1 = H.264, 2 = HEVC */
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int full_range;
    int hdr10;             /* 1 = 10-bit P010 HEVC Main10 HDR10 */
    int yuv444;            /* 1 = YUV 4:4:4 (HEVC FREXT / H264 High 444, ARGB input) */
} NvencShimConfig;

#define MAX_REG_CACHE 16

typedef struct RegEntry {
    void* d3d11_tex;
    NV_ENC_REGISTERED_PTR reg_ptr;
} RegEntry;

typedef struct NvencShimHandle {
    HMODULE dll;
    NV_ENCODE_API_FUNCTION_LIST api;
    void* encoder;
    NV_ENC_OUTPUT_PTR bitstream_buf;
    NV_ENC_INITIALIZE_PARAMS init_params;
    NV_ENC_CONFIG enc_config;
    NV_ENC_BUFFER_FORMAT buf_fmt;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    int rfi_enabled;
    RegEntry reg_cache[MAX_REG_CACHE];
    int reg_count;
    int last_status;
} NvencShimHandle;

static int load_nvenc_api(HMODULE* out_dll, NV_ENCODE_API_FUNCTION_LIST* out_api) {
    HMODULE dll = LoadLibraryW(L"nvEncodeAPI64.dll");
    if (!dll) return -1;
    PFN_NvEncodeAPICreateInstance create_fn =
        (PFN_NvEncodeAPICreateInstance)GetProcAddress(dll, "NvEncodeAPICreateInstance");
    if (!create_fn) {
        FreeLibrary(dll);
        return -2;
    }
    memset(out_api, 0, sizeof(*out_api));
    out_api->version = NV_ENCODE_API_FUNCTION_LIST_VER;
    if (create_fn(out_api) != NV_ENC_SUCCESS) {
        FreeLibrary(dll);
        return -3;
    }
    *out_dll = dll;
    return 0;
}

static int query_cap(
    NV_ENCODE_API_FUNCTION_LIST* api,
    void* encoder,
    GUID codec_guid,
    NV_ENC_CAPS cap
) {
    NV_ENC_CAPS_PARAM p;
    memset(&p, 0, sizeof(p));
    p.version = NV_ENC_CAPS_PARAM_VER;
    p.capsToQuery = cap;
    int val = 0;
    if (api->nvEncGetEncodeCaps(encoder, codec_guid, &p, &val) == NV_ENC_SUCCESS) {
        return val;
    }
    return 0;
}

int nvenc_shim_probe_caps(void* d3d11_device, NvencShimCaps* out_caps) {
    if (!out_caps) return -1;
    memset(out_caps, 0, sizeof(*out_caps));
    if (!d3d11_device) return -2;

    HMODULE dll = NULL;
    NV_ENCODE_API_FUNCTION_LIST api;
    if (load_nvenc_api(&dll, &api) != 0) {
        return -3;
    }

    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS sess;
    memset(&sess, 0, sizeof(sess));
    sess.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    sess.deviceType = NV_ENC_DEVICE_TYPE_DIRECTX;
    sess.device = d3d11_device;
    sess.apiVersion = NVENCAPI_VERSION;

    void* encoder = NULL;
    NVENCSTATUS open_st = api.nvEncOpenEncodeSessionEx(&sess, &encoder);
    if (open_st != NV_ENC_SUCCESS || !encoder) {
        FreeLibrary(dll);
        return (int)open_st + 100;
    }

    out_caps->available = 1;
    out_caps->supports_hevc_10bit =
        query_cap(&api, encoder, NV_ENC_CODEC_HEVC_GUID, NV_ENC_CAPS_SUPPORT_10BIT_ENCODE) > 0 ? 1 : 0;
    out_caps->supports_hevc_444 =
        query_cap(&api, encoder, NV_ENC_CODEC_HEVC_GUID, NV_ENC_CAPS_SUPPORT_YUV444_ENCODE) > 0 ? 1 : 0;
    out_caps->supports_h264_444 =
        query_cap(&api, encoder, NV_ENC_CODEC_H264_GUID, NV_ENC_CAPS_SUPPORT_YUV444_ENCODE) > 0 ? 1 : 0;
    out_caps->supports_rfi =
        query_cap(&api, encoder, NV_ENC_CODEC_HEVC_GUID, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) > 0 ? 1 : 0;

    api.nvEncDestroyEncoder(encoder);
    FreeLibrary(dll);
    return 0;
}

NvencShimHandle* nvenc_shim_create(
    void* d3d11_device,
    const NvencShimConfig* cfg,
    int* out_err_code
) {
    if (out_err_code) *out_err_code = 0;
    if (!d3d11_device || !cfg) {
        if (out_err_code) *out_err_code = -1;
        return NULL;
    }

    NvencShimHandle* h = (NvencShimHandle*)calloc(1, sizeof(NvencShimHandle));
    if (!h) {
        if (out_err_code) *out_err_code = -2;
        return NULL;
    }

    int load_rc = load_nvenc_api(&h->dll, &h->api);
    if (load_rc != 0) {
        if (out_err_code) *out_err_code = load_rc;
        free(h);
        return NULL;
    }

    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS sess;
    memset(&sess, 0, sizeof(sess));
    sess.version = NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    sess.deviceType = NV_ENC_DEVICE_TYPE_DIRECTX;
    sess.device = d3d11_device;
    sess.apiVersion = NVENCAPI_VERSION;

    NVENCSTATUS st = h->api.nvEncOpenEncodeSessionEx(&sess, &h->encoder);
    if (st != NV_ENC_SUCCESS || !h->encoder) {
        if (out_err_code) *out_err_code = (int)st;
        FreeLibrary(h->dll);
        free(h);
        return NULL;
    }

    int is_hevc = (cfg->codec == 2) ? 1 : 0;
    GUID codec_guid = is_hevc ? NV_ENC_CODEC_HEVC_GUID : NV_ENC_CODEC_H264_GUID;
    GUID preset_guid = NV_ENC_PRESET_P1_GUID;
    NV_ENC_TUNING_INFO tuning = NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;

    h->rfi_enabled =
        query_cap(&h->api, h->encoder, codec_guid, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) > 0 ? 1 : 0;

    /* Fetch driver-recommended preset config for P1 + ULTRA_LOW_LATENCY */
    NV_ENC_PRESET_CONFIG preset_cfg;
    memset(&preset_cfg, 0, sizeof(preset_cfg));
    preset_cfg.version = NV_ENC_PRESET_CONFIG_VER;
    preset_cfg.presetCfg.version = NV_ENC_CONFIG_VER;

    st = h->api.nvEncGetEncodePresetConfigEx(
        h->encoder,
        codec_guid,
        preset_guid,
        tuning,
        &preset_cfg
    );
    if (st != NV_ENC_SUCCESS) {
        if (out_err_code) *out_err_code = (int)st;
        h->api.nvEncDestroyEncoder(h->encoder);
        FreeLibrary(h->dll);
        free(h);
        return NULL;
    }

    h->enc_config = preset_cfg.presetCfg;
    h->enc_config.version = NV_ENC_CONFIG_VER;
    h->enc_config.gopLength = NVENC_INFINITE_GOPLENGTH;
    h->enc_config.frameIntervalP = 1; /* IPP only, ZERO B-frames */
    h->enc_config.frameFieldMode = NV_ENC_PARAMS_FRAME_FIELD_MODE_FRAME;

    uint32_t bps = cfg->bitrate_kbps * 1000u;
    uint32_t fps = cfg->fps > 0 ? cfg->fps : 60u;
    h->enc_config.rcParams.version = NV_ENC_RC_PARAMS_VER;
    h->enc_config.rcParams.rateControlMode = NV_ENC_PARAMS_RC_CBR;
    h->enc_config.rcParams.averageBitRate = bps;
    h->enc_config.rcParams.maxBitRate = bps;
    /* Tight 1.5-frame VBV buffer for ultra-low latency without keyframe spikes */
    h->enc_config.rcParams.vbvBufferSize = (bps / fps) * 3u / 2u;
    h->enc_config.rcParams.vbvInitialDelay = h->enc_config.rcParams.vbvBufferSize;
    h->enc_config.rcParams.zeroReorderDelay = 1;
    h->enc_config.rcParams.lowDelayKeyFrameScale = 2;

    if (is_hevc) {
        NV_ENC_CONFIG_HEVC* hc = &h->enc_config.encodeCodecConfig.hevcConfig;
        hc->idrPeriod = NVENC_INFINITE_GOPLENGTH;
        hc->repeatSPSPPS = 1;
        hc->maxNumRefFramesInDPB = h->rfi_enabled ? 4 : 1;

        if (cfg->yuv444) {
            h->enc_config.profileGUID = NV_ENC_HEVC_PROFILE_FREXT_GUID;
            hc->chromaFormatIDC = 3;
            hc->pixelBitDepthMinus8 = 0;
            h->buf_fmt = NV_ENC_BUFFER_FORMAT_ARGB;
        } else if (cfg->hdr10) {
            h->enc_config.profileGUID = NV_ENC_HEVC_PROFILE_MAIN10_GUID;
            hc->chromaFormatIDC = 1;
            hc->pixelBitDepthMinus8 = 2;
            h->buf_fmt = NV_ENC_BUFFER_FORMAT_YUV420_10BIT;
        } else {
            h->enc_config.profileGUID = NV_ENC_HEVC_PROFILE_MAIN_GUID;
            hc->chromaFormatIDC = 1;
            hc->pixelBitDepthMinus8 = 0;
            h->buf_fmt = NV_ENC_BUFFER_FORMAT_NV12;
        }

        /* Explicit VUI color metadata so iOS VideoToolbox & Metal render exact colors */
        hc->hevcVUIParameters.videoSignalTypePresentFlag = 1;
        hc->hevcVUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        hc->hevcVUIParameters.videoFullRangeFlag = cfg->full_range ? 1 : 0;
        hc->hevcVUIParameters.colourDescriptionPresentFlag = 1;
        if (cfg->hdr10 && !cfg->yuv444) {
            /* BT.2020 + SMPTE ST 2084 (PQ HDR10) */
            hc->hevcVUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
            hc->hevcVUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
            hc->hevcVUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
        } else {
            /* BT.709 SDR (Full or Studio range) */
            hc->hevcVUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            hc->hevcVUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
            hc->hevcVUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
        }
    } else {
        NV_ENC_CONFIG_H264* ac = &h->enc_config.encodeCodecConfig.h264Config;
        ac->idrPeriod = NVENC_INFINITE_GOPLENGTH;
        ac->repeatSPSPPS = 1;
        ac->maxNumRefFrames = h->rfi_enabled ? 4 : 1;

        if (cfg->yuv444) {
            h->enc_config.profileGUID = NV_ENC_H264_PROFILE_HIGH_444_GUID;
            ac->chromaFormatIDC = 3;
            h->buf_fmt = NV_ENC_BUFFER_FORMAT_ARGB;
        } else {
            h->enc_config.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
            ac->chromaFormatIDC = 1;
            h->buf_fmt = NV_ENC_BUFFER_FORMAT_NV12;
        }

        ac->h264VUIParameters.videoSignalTypePresentFlag = 1;
        ac->h264VUIParameters.videoFormat = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
        ac->h264VUIParameters.videoFullRangeFlag = cfg->full_range ? 1 : 0;
        ac->h264VUIParameters.colourDescriptionPresentFlag = 1;
        ac->h264VUIParameters.colourPrimaries = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        ac->h264VUIParameters.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        ac->h264VUIParameters.colourMatrix = NV_ENC_VUI_MATRIX_COEFFS_BT709;
    }

    memset(&h->init_params, 0, sizeof(h->init_params));
    h->init_params.version = NV_ENC_INITIALIZE_PARAMS_VER;
    h->init_params.encodeGUID = codec_guid;
    h->init_params.presetGUID = preset_guid;
    h->init_params.tuningInfo = tuning;
    h->init_params.encodeWidth = cfg->width;
    h->init_params.encodeHeight = cfg->height;
    h->init_params.darWidth = cfg->width;
    h->init_params.darHeight = cfg->height;
    h->init_params.frameRateNum = fps;
    h->init_params.frameRateDen = 1;
    h->init_params.enableEncodeAsync = 0;
    h->init_params.enablePTD = 1;
    h->init_params.maxEncodeWidth = cfg->width;
    h->init_params.maxEncodeHeight = cfg->height;
    h->init_params.encodeConfig = &h->enc_config;

    st = h->api.nvEncInitializeEncoder(h->encoder, &h->init_params);
    if (st != NV_ENC_SUCCESS) {
        if (out_err_code) *out_err_code = (int)st;
        h->api.nvEncDestroyEncoder(h->encoder);
        FreeLibrary(h->dll);
        free(h);
        return NULL;
    }

    NV_ENC_CREATE_BITSTREAM_BUFFER bs_buf;
    memset(&bs_buf, 0, sizeof(bs_buf));
    bs_buf.version = NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
    st = h->api.nvEncCreateBitstreamBuffer(h->encoder, &bs_buf);
    if (st != NV_ENC_SUCCESS) {
        if (out_err_code) *out_err_code = (int)st;
        h->api.nvEncDestroyEncoder(h->encoder);
        FreeLibrary(h->dll);
        free(h);
        return NULL;
    }

    h->bitstream_buf = bs_buf.bitstreamBuffer;
    h->width = cfg->width;
    h->height = cfg->height;
    h->fps = fps;
    return h;
}

static NV_ENC_REGISTERED_PTR get_or_register_d3d11_tex(
    NvencShimHandle* h,
    void* d3d11_tex,
    NVENCSTATUS* out_st
) {
    for (int i = 0; i < h->reg_count; ++i) {
        if (h->reg_cache[i].d3d11_tex == d3d11_tex) {
            *out_st = NV_ENC_SUCCESS;
            return h->reg_cache[i].reg_ptr;
        }
    }

    /* Evict oldest entry if ring cache is full */
    if (h->reg_count >= MAX_REG_CACHE) {
        NVENCSTATUS status = h->api.nvEncUnregisterResource(h->encoder, h->reg_cache[0].reg_ptr);
        if (status != NV_ENC_SUCCESS) {
            *out_st = status;
            return NULL;
        }
        ID3D11Texture2D* texture = h->reg_cache[0].d3d11_tex;
        texture->lpVtbl->Release(texture);
        memmove(&h->reg_cache[0], &h->reg_cache[1], sizeof(RegEntry) * (MAX_REG_CACHE - 1));
        h->reg_count = MAX_REG_CACHE - 1;
    }

    NV_ENC_REGISTER_RESOURCE rr;
    memset(&rr, 0, sizeof(rr));
    rr.version = NV_ENC_REGISTER_RESOURCE_VER;
    rr.resourceType = NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    rr.width = h->width;
    rr.height = h->height;
    rr.pitch = 0;
    rr.subResourceIndex = 0;
    rr.resourceToRegister = d3d11_tex;
    rr.bufferFormat = h->buf_fmt;
    rr.bufferUsage = NV_ENC_INPUT_IMAGE;

    NVENCSTATUS st = h->api.nvEncRegisterResource(h->encoder, &rr);
    *out_st = st;
    if (st != NV_ENC_SUCCESS) {
        return NULL;
    }

    ID3D11Texture2D* texture = d3d11_tex;
    texture->lpVtbl->AddRef(texture);
    h->reg_cache[h->reg_count].d3d11_tex = d3d11_tex;
    h->reg_cache[h->reg_count].reg_ptr = rr.registeredResource;
    h->reg_count++;
    return rr.registeredResource;
}

int nvenc_shim_encode_d3d11(
    NvencShimHandle* h,
    void* d3d11_tex,
    uint64_t timestamp_us,
    int force_idr,
    uint8_t** out_buf,
    uint32_t* out_len,
    int* out_is_idr
) {
    if (!h || !d3d11_tex || !out_buf || !out_len || !out_is_idr) return -1;
    *out_buf = NULL;
    *out_len = 0;
    *out_is_idr = 0;

    NVENCSTATUS st = NV_ENC_SUCCESS;
    NV_ENC_REGISTERED_PTR reg = get_or_register_d3d11_tex(h, d3d11_tex, &st);
    if (st != NV_ENC_SUCCESS || !reg) {
        h->last_status = (int)st;
        return (int)st;
    }

    NV_ENC_MAP_INPUT_RESOURCE map;
    memset(&map, 0, sizeof(map));
    map.version = NV_ENC_MAP_INPUT_RESOURCE_VER;
    map.registeredResource = reg;
    st = h->api.nvEncMapInputResource(h->encoder, &map);
    if (st != NV_ENC_SUCCESS) {
        h->last_status = (int)st;
        return (int)st;
    }

    NV_ENC_PIC_PARAMS pic;
    memset(&pic, 0, sizeof(pic));
    pic.version = NV_ENC_PIC_PARAMS_VER;
    pic.inputWidth = h->width;
    pic.inputHeight = h->height;
    pic.inputPitch = 0;
    pic.inputBuffer = map.mappedResource;
    pic.outputBitstream = h->bitstream_buf;
    pic.bufferFmt = map.mappedBufferFmt;
    pic.pictureStruct = NV_ENC_PIC_STRUCT_FRAME;
    pic.inputTimeStamp = timestamp_us;
    if (force_idr) {
        pic.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    }

    st = h->api.nvEncEncodePicture(h->encoder, &pic);
    h->api.nvEncUnmapInputResource(h->encoder, map.mappedResource);
    if (st != NV_ENC_SUCCESS) {
        h->last_status = (int)st;
        return (int)st;
    }

    NV_ENC_LOCK_BITSTREAM lock;
    memset(&lock, 0, sizeof(lock));
    lock.version = NV_ENC_LOCK_BITSTREAM_VER;
    lock.outputBitstream = h->bitstream_buf;
    st = h->api.nvEncLockBitstream(h->encoder, &lock);
    if (st != NV_ENC_SUCCESS) {
        h->last_status = (int)st;
        return (int)st;
    }

    if (lock.bitstreamSizeInBytes > 0 && lock.bitstreamBufferPtr) {
        uint8_t* copy = (uint8_t*)malloc(lock.bitstreamSizeInBytes);
        if (copy) {
            memcpy(copy, lock.bitstreamBufferPtr, lock.bitstreamSizeInBytes);
            *out_buf = copy;
            *out_len = lock.bitstreamSizeInBytes;
            *out_is_idr = (lock.pictureType == NV_ENC_PIC_TYPE_IDR) ? 1 : 0;
        }
    }

    h->api.nvEncUnlockBitstream(h->encoder, h->bitstream_buf);
    return 0;
}

void nvenc_shim_free_buffer(uint8_t* ptr) {
    if (ptr) free(ptr);
}

int nvenc_shim_invalidate_ref_frames(NvencShimHandle* h, uint64_t invalid_timestamp_us) {
    if (!h || !h->encoder || !h->rfi_enabled) return -1;
    NVENCSTATUS st = h->api.nvEncInvalidateRefFrames(h->encoder, invalid_timestamp_us);
    return (int)st;
}

int nvenc_shim_reconfigure_bitrate(NvencShimHandle* h, uint32_t bitrate_kbps, uint32_t fps) {
    if (!h || !h->encoder) return -1;
    uint32_t bps = bitrate_kbps * 1000u;
    uint32_t f = fps > 0 ? fps : h->fps;
    h->fps = f;
    h->enc_config.rcParams.averageBitRate = bps;
    h->enc_config.rcParams.maxBitRate = bps;
    h->enc_config.rcParams.vbvBufferSize = (bps / f) * 3u / 2u;
    h->enc_config.rcParams.vbvInitialDelay = h->enc_config.rcParams.vbvBufferSize;
    h->init_params.frameRateNum = f;
    h->init_params.encodeConfig = &h->enc_config;

    NV_ENC_RECONFIGURE_PARAMS rec;
    memset(&rec, 0, sizeof(rec));
    rec.version = NV_ENC_RECONFIGURE_PARAMS_VER;
    rec.reInitEncodeParams = h->init_params;
    rec.resetEncoder = 0;
    rec.forceIDR = 0;

    return (int)h->api.nvEncReconfigureEncoder(h->encoder, &rec);
}

int nvenc_shim_is_rfi_enabled(const NvencShimHandle* h) {
    return (h && h->rfi_enabled) ? 1 : 0;
}

void nvenc_shim_destroy(NvencShimHandle* h) {
    if (!h) return;
    if (h->encoder) {
        for (int i = 0; i < h->reg_count; ++i) {
            h->api.nvEncUnregisterResource(h->encoder, h->reg_cache[i].reg_ptr);
        }
        if (h->bitstream_buf) {
            h->api.nvEncDestroyBitstreamBuffer(h->encoder, h->bitstream_buf);
        }
        h->api.nvEncDestroyEncoder(h->encoder);
    }
    for (int i = 0; i < h->reg_count; ++i) {
        ID3D11Texture2D* texture = h->reg_cache[i].d3d11_tex;
        texture->lpVtbl->Release(texture);
    }
    if (h->dll) {
        FreeLibrary(h->dll);
    }
    free(h);
}
