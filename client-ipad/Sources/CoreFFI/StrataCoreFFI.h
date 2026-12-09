#ifndef STRATA_CORE_FFI_H
#define STRATA_CORE_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct StrataGroupHandle StrataGroupHandle;
typedef struct StrataRtcHandle StrataRtcHandle;

typedef struct StrataCoreCallbacks {
    void (*event)(void *ctx, uint32_t kind, const uint8_t *data, size_t len);
    void (*video)(void *ctx, const uint8_t *data, size_t len, uint32_t flags, uint8_t codec, uint64_t pts_us, uint32_t width, uint32_t height);
    void (*audio)(void *ctx, const uint8_t *data, size_t len);
} StrataCoreCallbacks;

void strata_free_string(char *ptr);

char *strata_group_generate_code(void);
bool strata_group_validate_code(const char *code);

StrataGroupHandle *strata_group_start(const char *config_json, StrataCoreCallbacks callbacks, void *ctx);
bool strata_group_remove_card(StrataGroupHandle *handle, const char *target_device_id);
bool strata_group_inject_lan_peer(StrataGroupHandle *handle, const char *peer_json);
bool strata_group_remove_lan_peer(StrataGroupHandle *handle, const char *device_id);
bool strata_group_diagnose_network(StrataGroupHandle *handle, const char *turn_json);
void strata_group_destroy(StrataGroupHandle *handle);

bool strata_diag_run(const char *turn_json, StrataCoreCallbacks callbacks, void *ctx);
bool strata_test_worker(const char *worker_url, StrataCoreCallbacks callbacks, void *ctx);

StrataRtcHandle *strata_rtc_connect(StrataGroupHandle *group, const char *peer_id, StrataCoreCallbacks callbacks, void *ctx);
StrataRtcHandle *strata_rtc_connect_with_codec(StrataGroupHandle *group, const char *peer_id, const char *codec, StrataCoreCallbacks callbacks, void *ctx);
StrataRtcHandle *strata_rtc_connect_v5(StrataGroupHandle *group, const char *options_json, StrataCoreCallbacks callbacks, void *ctx);
StrataRtcHandle *strata_rtc_connect_assist(const char *options_json, StrataCoreCallbacks callbacks, void *ctx);
StrataRtcHandle *strata_rtc_connect_manual(StrataGroupHandle *group, const char *options_json, StrataCoreCallbacks callbacks, void *ctx);
StrataRtcHandle *strata_rtc_connect_headless(StrataGroupHandle *group, const char *options_json, StrataCoreCallbacks callbacks, void *ctx);

void strata_rtc_disconnect(StrataRtcHandle *handle);
void strata_rtc_network_changed(StrataRtcHandle *handle);

bool strata_rtc_send_input(StrataRtcHandle *handle, const char *json_ptr);
bool strata_rtc_send_input_bin(StrataRtcHandle *handle, const uint8_t *data, size_t len);
bool strata_rtc_send_mic_opus(StrataRtcHandle *handle, const uint8_t *data, size_t len);
bool strata_rtc_request_keyframe(StrataRtcHandle *handle, uint32_t last_good_frame_id, bool force_idr);
bool strata_rtc_send_control(StrataRtcHandle *handle, const char *json_ptr);
bool strata_rtc_send_control_stream(StrataRtcHandle *handle, uint8_t stream_id, const char *json_ptr);
void strata_rtc_destroy(StrataRtcHandle *handle);

#ifdef __cplusplus
}
#endif

#endif
