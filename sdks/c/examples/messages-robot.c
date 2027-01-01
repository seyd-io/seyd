// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
/* messages-robot.c — the ways a message can matter, in C (ADR 0013).
 *
 * The same channels as examples/messages-robot/seydd.toml: a position where the
 * newest counts, a log where every line arrives, a map kept for each operator
 * who joins, and a mode command that must arrive, but not late.
 *
 *   ./messages-robot <robot_id> <signal_url> [credential_path]
 */

#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>
#include <time.h>

#include "seyd.h"

static volatile atomic_bool running = true;

static void on_sigint(int sig) {
    (void)sig;
    atomic_store(&running, false);
}

/* Callbacks arrive on one Seyd thread and must not block: print and return. */

static void on_command(void *user, uint8_t channel, const uint8_t *data,
                       size_t len) {
    (void)user;
    printf("command (channel %u): %.*s\n", channel, (int)len, (const char *)data);
}

static void on_message_gap(void *user, const char *session_id, uint8_t channel,
                           uint32_t missed, const char *reason) {
    (void)user;
    /* `too-old` is a command that was not carried out; the operator is told. */
    printf("%u message(s) missing on channel %u for %s: %s\n", missed, channel,
           session_id, reason);
}

static void on_silence(void *user, uint8_t channel, bool silent) {
    (void)user;
    (void)channel; /* only `drive` has a deadline */
    /* Here a real robot stops its motors. */
    printf("%s\n", silent ? "stop: nobody is driving" : "driving again");
}

/* Add a channel and say how it treats its messages. 0 when that failed. */
static uint8_t add(seyd_agent *agent, seyd_channel_kind kind, const char *name,
                   seyd_message_options options) {
    uint8_t id = 0;
    seyd_channel_config cfg = {.kind = kind, .name = name};
    if (seyd_channel_add(agent, &cfg, &id) != SEYD_OK ||
        seyd_channel_set_message_options(agent, id, &options) != SEYD_OK) {
        fprintf(stderr, "%s: %s\n", name, seyd_last_error());
        return 0;
    }
    return id;
}

static void push(seyd_agent *agent, uint8_t channel, const char *text) {
    if (seyd_push_message(agent, channel, (const uint8_t *)text,
                          strlen(text)) != SEYD_OK) {
        fprintf(stderr, "not sent: %s\n", seyd_last_error());
    }
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: %s <robot_id> <signal_url> [credential_path]\n",
                argv[0]);
        return 2;
    }
    signal(SIGINT, on_sigint);
    seyd_init_logging("info");

    seyd_config cfg = {.robot_id = argv[1],
                       .signal_url = argv[2],
                       .credential_path = argc > 3 ? argv[3] : "./robot.key",
                       .ipv6 = true,
                       .port_mapping = true};
    seyd_callbacks callbacks = {.on_command = on_command};
    seyd_agent *agent = NULL;
    if (seyd_agent_create(&cfg, &callbacks, &agent) != SEYD_OK) {
        fprintf(stderr, "create: %s\n", seyd_last_error());
        return 1;
    }
    seyd_set_on_message_gap(agent, on_message_gap, NULL);
    seyd_set_on_silence(agent, on_silence, NULL);

    /* All zeroes: the newest message counts, and 1 MiB is the most. */
    uint8_t position = add(agent, SEYD_CHANNEL_SENSOR, "position",
                           (seyd_message_options){0});
    uint8_t log = add(agent, SEYD_CHANNEL_SENSOR, "log",
                      (seyd_message_options){.delivery = SEYD_DELIVERY_EVERY});
    uint8_t map = add(agent, SEYD_CHANNEL_SENSOR, "map",
                      (seyd_message_options){.retain = true});
    uint8_t mode = add(agent, SEYD_CHANNEL_COMMAND, "mode",
                       (seyd_message_options){.delivery = SEYD_DELIVERY_EVERY,
                                              .max_message_bytes = 4096,
                                              .max_age_ms = 2000});
    /* Sent many times a second. Half a second without one is a lost operator. */
    uint8_t drive = add(agent, SEYD_CHANNEL_COMMAND, "drive",
                        (seyd_message_options){0});
    if (!position || !log || !map || !mode || !drive ||
        seyd_channel_set_deadline(agent, drive, 500) != SEYD_OK ||
        seyd_agent_start(agent) != SEYD_OK) {
        fprintf(stderr, "start: %s\n", seyd_last_error());
        seyd_agent_destroy(agent);
        return 1;
    }

    /* Once, before anyone is there: each operator gets it on joining. */
    static uint8_t grid[200 * 1000];
    seyd_push_message(agent, map, grid, sizeof grid);

    for (unsigned tick = 0; atomic_load(&running); tick++) {
        char text[64];
        snprintf(text, sizeof text, "{\"x\":%u}", tick);
        push(agent, position, text);
        if (tick % 50 == 0) push(agent, log, "{\"text\":\"still here\"}");
        struct timespec hz10 = {.tv_nsec = 100 * 1000 * 1000};
        nanosleep(&hz10, NULL);
    }
    seyd_agent_destroy(agent);
    return 0;
}
