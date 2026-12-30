// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// mode-switch.ts — commands that must arrive, and what to show the operator.
//
// The robot declares its `mode` channel `delivery = "every"`
// (examples/messages-robot/seydd.toml) and reports the mode it is in on a
// sensor channel. The screen shows what the robot reports, never what was
// clicked: arriving at the robot is not the same as being done.
import type { SeydSession } from '@seyd/core';

export function modeSwitch(session: SeydSession, show: (text: string) => void): (mode: string) => void {
  session.on('sensor', ({ channel, data }) => {
    if (channel.name === 'state') show(`Mode: ${(data as { mode: string }).mode}`);
  });

  session.on('message-gap', ({ channel, missed, reason }) => {
    // Your own commands that never left, because the link died. They are not
    // sent later: ask again if it still makes sense.
    if (reason === 'not-sent') show(`${missed} command(s) on ${channel.name} were not sent`);
    // Held up by the network for so long that the robot did not act on it.
    else if (reason === 'too-old') show(`${missed} command(s) on ${channel.name} came too late and were dropped`);
    // Sensor messages this browser was too slow to take.
    else show(`${missed} message(s) on ${channel.name} are missing`);
  });

  return (mode) => {
    // False means nothing was sent: not connected, no such channel, too large,
    // the queue is full, or someone else is driving.
    if (!session.send('mode', { mode })) show('Not sent');
    else show(`Asked for ${mode}…`);
  };
}
