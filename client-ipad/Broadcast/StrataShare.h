#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct StrataShareSocket StrataShareSocket;

StrataShareSocket *strata_share_open(const char *bind_address);
char *strata_share_info(const StrataShareSocket *socket);
char *strata_share_poll(StrataShareSocket *socket);
bool strata_share_answer(StrataShareSocket *socket, uint32_t session_id, bool allow);
bool strata_share_format(StrataShareSocket *socket, uint32_t width, uint32_t height);
bool strata_share_video(StrataShareSocket *socket, uint32_t id, uint64_t time_us,
                        bool key, const uint8_t *data, size_t length);
void strata_share_close(StrataShareSocket *socket);
void strata_share_free_string(char *value);
