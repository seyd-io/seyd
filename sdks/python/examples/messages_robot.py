#!/usr/bin/env python3
# Copyright 2026 Anton Gravestam
# SPDX-License-Identifier: Apache-2.0
"""The ways a message can matter, in Python (ADR 0013).

The same channels as examples/messages-robot/seydd.toml: a position where the
newest counts, a log where every line arrives, a map kept for each operator who
joins, a drive command that must keep coming, and a mode command that must
arrive, but not late.

    python3 messages_robot.py <robot_id> <signal_url> [credential_path]
"""

import itertools
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from seyd import Agent, ChannelKind, Delivery  # noqa: E402


def main(robot_id: str, signal_url: str, credential_path: str = "./robot.key") -> None:
    with Agent(robot_id, signal_url, credential_path=credential_path) as agent:
        position = agent.add_channel(ChannelKind.SENSOR, "position")
        log = agent.add_channel(ChannelKind.SENSOR, "log", delivery=Delivery.EVERY)
        map_ = agent.add_channel(
            ChannelKind.SENSOR, "map", codec="octet-stream", retain=True
        )
        # Sent many times a second. Half a second without one is a lost operator.
        drive = agent.add_channel(ChannelKind.COMMAND, "drive", deadline_ms=500)
        agent.add_channel(
            ChannelKind.COMMAND,
            "mode",
            delivery=Delivery.EVERY,
            max_message_bytes=4096,
            max_age_ms=2000,  # the default for commands on EVERY
        )

        # Handlers run on one Seyd thread and must not block.
        agent.on_command = lambda channel, payload: print(
            "drive:" if channel == drive.id else "mode:", payload.decode()
        )
        # Once when the commands stop, whatever the cause, and once when they are back.
        agent.on_silence = lambda channel, silent: print(
            "stop: nobody is driving" if silent else "driving again"
        )
        # "too-old" is a command that was not carried out; the operator is told.
        agent.on_message_gap = lambda session, channel, missed, reason: print(
            f"{missed} message(s) missing on channel {channel}: {reason}"
        )
        agent.start()

        # Once, before anyone is there: each operator gets it on joining.
        agent.push_message(map_, bytes(200_000))

        for tick in itertools.count():
            agent.push_message(position, {"x": tick})
            if tick % 50 == 0:
                agent.push_message(log, {"text": "still here"})
            time.sleep(0.1)


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    try:
        main(*sys.argv[1:4])
    except KeyboardInterrupt:
        pass
