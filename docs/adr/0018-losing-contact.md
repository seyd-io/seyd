# ADR 0018: A channel can say how long it may be silent

**Status:** accepted, 2027-01-01. Built.

## Context

A robot that is driven over the internet will lose its operator now and then. What
it must do then is the robot's business: stop, hover, hold. *When* was left to each
integrator. The Tello bridge has its own timer for sticks, and the camera demo
another, and two of the three faults found while flying came from such timers (PLAN 25).

What Seyd told a robot was too late or too little. `session ended` comes at once when
the operator closes the page, but up to ten seconds after a pulled cable. `max_age_ms`
and the gap event (ADR 0013) judge messages that arrive, and here none does. The operator
had the same problem the other way: a position that stops updating looks like a robot
standing still.

ROS 2 and DDS call this the *deadline* of a topic.

## Decision

**A sensor or command channel can have a `deadline_ms`**: the longest it may go without
a message. 0, the default, is no limit. The receiving end watches it and reports two
things, each once: the channel went silent, and it is back.

- **One rule, whatever the cause.** A pulled cable, a closed page, a hidden tab, a
  crashed script and an operator who let go all look the same: nothing came in time.
  The end of a session does not shorten the wait, so a quick reconnect inside the
  deadline is not a silence.
- **Commands: the robot watches, from the first command on.** A robot nobody has driven
  is not reported as silent. A command that is refused or too old does not count. The
  watch belongs to the channel and not to the session: when a new driver takes over in
  time, nothing is reported.
- **Order is kept.** The report comes after the last command and before the next one.
- **Sensors: the pilot watches, from the moment it is connected**, so a sensor that
  never said anything is reported too. The robot announces `deadline_ms` with the
  channel, and a page can set its own. Between two connections nothing is reported,
  since the session's state already says it.
- **The daemon can act on it alone.** `on_silence` on a command channel is a message
  that `seydd` hands to the channel's `output`, as if the operator had sent it. A robot
  that understands a stop command then stops with no code of its own.
- **The SDK does not repeat commands.** The operator's page has to send more often than
  the deadline. If Seyd repeated the last one, a page that had hung would still drive.

On the wire, `deadline_ms` is one more field of a channel in `announce` and `welcome`,
left out when it is 0. Older versions ignore it. `seyd_message_options` cannot grow
(ADR 0004), so C has `seyd_channel_set_deadline` and `seyd_set_on_silence`.

## Consequences

- It is not a safety function. It runs in the same computer and the same program as the
  rest of Seyd, and says nothing if that stops. A robot that can hurt someone needs its
  own stop, near the motors, that does not depend on Seyd.
- A deadline shorter than the ordinary unevenness of a mobile network stops the robot
  for nothing. Several sending intervals, and seldom below 300 ms, is a place to start.
- A browser slows the timers of a hidden tab to about one a second. Commands then miss
  a short deadline, which is right: nobody is looking.
- Left from PLAN 41: an observer who asks for the wheel, or gets it when the driver
  leaves. That needs the cloud, and is a decision of its own.
