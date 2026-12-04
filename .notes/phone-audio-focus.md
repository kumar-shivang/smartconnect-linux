# Pause phone media when PC playback starts

## What changed

Starting or resuming desktop playback sends a pause to incoming phone media. The
phone stays paused until playback is resumed manually.

## How it works

The daemon reads the PulseAudio-compatible mixer's stream events and compares
active playback stream IDs with the preceding snapshot. It ignores system
notification sounds, muted or unrouted streams, and Smart Connect and Bluetooth
inputs. The first snapshot establishes a baseline.

For network playback, the stream host reports recent phone audio and whether
a cellular call is active. The daemon sends Android's dedicated media pause
key through service 16. For Bluetooth, it matches a playing A2DP input to the
paired phone by address and uses that device's BlueZ AVRCP pause method.

## Why

Mixer events cover desktop applications without requiring MPRIS support.
Applications that keep a silent output stream open may resume without changing
the stream state. Checking the incoming route keeps an idle phone connection
from receiving a pause. The dedicated pause command cannot toggle paused media
back into playback.

## Verification

The release workspace build and test suite passed. On a paired phone, starting a
desktop playback stream paused media forwarded over Wi-Fi. The same test over
Bluetooth changed the BlueZ player's status from playing to paused.
