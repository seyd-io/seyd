#!/usr/bin/env python3
# Copyright 2026 Anton Gravestam
# SPDX-License-Identifier: Apache-2.0
"""The robot's side of the two TCP channels in seydd.toml. No dependencies.

Start it before or after the daemon. It publishes a map once, which the daemon
keeps for every operator who joins, and prints each command on `mode`.
"""
import socket
import struct
import time

# Each message, in both directions, is preceded by its length:
LENGTH = struct.Struct("!I")  # 4 bytes, most significant first


def publish_map(data: bytes) -> None:
    """The daemon listens on the channel's `input`."""
    while True:
        try:
            with socket.create_connection(("127.0.0.1", 5005)) as s:
                s.sendall(LENGTH.pack(len(data)) + data)
            return
        except ConnectionRefusedError:
            time.sleep(0.5)  # the daemon is not up yet


def commands():
    """The daemon connects to the channel's `output`, and again if we restart."""
    with socket.create_server(("127.0.0.1", 5011)) as server:
        while True:
            conn, _ = server.accept()
            with conn, conn.makefile("rb") as stream:
                while len(head := stream.read(LENGTH.size)) == LENGTH.size:
                    (length,) = LENGTH.unpack(head)
                    payload = stream.read(length)
                    if len(payload) < length:
                        break  # cut off half way: not a command
                    yield payload


if __name__ == "__main__":
    publish_map(bytes(200_000))  # a 200 kB occupancy grid, all free
    print("map published")
    for command in commands():
        # Do not block here for more than two seconds: the daemon then takes
        # this program for stuck, and reconnects without what was waiting.
        print("mode:", command.decode())
