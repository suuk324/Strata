#ifndef STRATA_CORE_FFI_H
#define STRATA_CORE_FFI_H

#include <stddef.h>
#include <stdint.h>

// Callbacks run serially on a Rust worker. Copy payloads before returning.
// The callback context must stay valid until strata_group_destroy returns.
// Call destroy once, from outside the worker callback.
typedef struct {
    // 1: devices JSON, 2: state JSON, 3: route JSON, 4: control payload,
    // 5: ingress stats JSON, 6: input payload, 7: control send error.
    void (*event)(void *, uint32_t, const uint8_t *, size_t);
    // Annex B access unit. Codec is 264 or 265. Zero dimensions are unknown.
    void (*video)(void *, const uint8_t *, size_t, uint32_t, uint8_t,
                  uint64_t, uint32_t, uint32_t);
    // 48 kHz stereo Opus packet.
    void (*audio)(void *, const uint8_t *, size_t);
} StrataCoreCallbacks;

// UTF-8 bytes without a NUL terminator. Returns the required capacity.
size_t strata_group_generate_code(uint8_t *out, size_t capacity);
uint8_t strata_group_validate_code(const uint8_t *code, size_t len);

// Returns zero on failure. Use an empty worker URL for the MQTT fallback.
uint64_t strata_group_start(const uint8_t *code, size_t code_len,
                            const uint8_t *worker, size_t worker_len,
                            const uint8_t *device, size_t device_len,
                            StrataCoreCallbacks callbacks, void *context);
void strata_group_destroy(uint64_t handle);

// One RTC connection per group handle. Return values indicate queue acceptance.
uint8_t strata_rtc_connect(uint64_t handle, const uint8_t *target, size_t len);
uint8_t strata_rtc_connect_with_codec(uint64_t handle, const uint8_t *target, size_t len, uint8_t prefer_hevc);
uint8_t strata_rtc_disconnect(uint64_t handle);
uint8_t strata_rtc_network_changed(uint64_t handle);
uint8_t strata_rtc_send_input(uint64_t handle, const uint8_t *data, size_t len);
uint8_t strata_rtc_send_control(uint64_t handle, const uint8_t *data, size_t len);

#endif
