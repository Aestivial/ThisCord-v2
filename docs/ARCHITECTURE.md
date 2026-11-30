# Architecture

## Runtime shape

The eframe/egui main thread owns presentation and user input. It exchanges
bounded commands and events with a Tokio network runtime. Audio capture and
playback run independently with bounded handoff queues. Local persistence is a
separate DPAPI-backed store.

```text
egui UI
  | bounded commands/events
Tokio network manager ---- reliable QUIC streams (admission, state, chat, ACK)
  |                       `-- QUIC datagrams (voice)
  | received Opus frames
audio workers (capture -> encode / jitter -> decode -> playback)

DPAPI store <---- identity, contacts, bounded history, settings, host definition
```

This separation keeps rendering responsive when disk, network, or audio work is
slow. Queue limits and message/frame size limits are part of the safety model,
not tuning suggestions.

## Connection model

Every process binds a QUIC UDP endpoint. Hosting defaults to UDP `7462`, while
tests can request an ephemeral port. The endpoint advertised in an invite must
be a manually supplied, reachable numeric IPv4 or bracketed IPv6 socket
address. ThisCord performs no DNS lookup, public-IP discovery, NAT traversal,
STUN, TURN, or relay fallback.

Both sides present certificates. An outbound connection accepts only the
certificate fingerprint embedded in its invite. The admission stream then
presents the capability token, invite purpose, and nickname within a bounded
deadline. TLS is restricted to version 1.3 and protocol ALPN `thiscord/2`; 0-RTT
application data is not part of the design.

## Conversation routes

| Conversation | Reliable text path | Voice path | Who can access plaintext |
| --- | --- | --- | --- |
| Friend DM/call | Direct authenticated friend connection | Direct QUIC datagrams | The two connected friends |
| Community channel | Member to host; host validates and broadcasts | Member to host; host validates and forwards datagrams | Members receiving it and the community host |

Messages receive an acknowledgement only from the expected authenticated route.
The UI can therefore distinguish accepted/sent messages from rejected or timed
out submissions. Acknowledgement does not mean every community member read or
received a message.

## Community state

One member owns and hosts a community. The host is authoritative for membership,
channel definitions, kicks, and routed conversation state. The limit is eight
people including the host, with at most 32 channels. The persisted definition
lets the owner reopen the same local community, but remote availability and
history synchronization are not cloud-backed.

Community invite capabilities are reusable until their 15-minute expiry, so one
invite may admit multiple eligible members. Refreshing or revoking capabilities
blocks new admissions only; existing connections remain active until they leave,
disconnect, or are removed.

Disconnect closes all active links and the process UDP endpoint, clears the
advertised endpoint and invitation capabilities, and emits an offline event to
the UI. The existing connection-settings action is the explicit way to create a
new listener. A host removes a closed community member from its room state and
broadcasts the resulting voice state to remaining members in that room.

## Voice

Voice uses mono Opus speech frames targeting 24 kbit/s and 20 ms per frame.
Datagrams include a protocol version, conversation identity, authenticated
sender attribution, stream ID, sequence number, and bounded payload. Receivers
discard malformed, oversized, stale, and wrong-conversation frames. Playout
buffers up to three ticks at the start of a burst. For an isolated missing
frame, it tries Opus in-band FEC from the next packet while keeping that packet
queued for its own tick. When redundancy is unavailable, Opus conceals the gap.
The local output queue is capped at 80 ms so an audio scheduling stall does not
leave a long backlog of stale speech. Outbound capture is scoped to the voice
conversation that opened it.

Mute stops local audio transmission. Deafen suppresses local playback; it must
not prevent a community host from forwarding other participants' audio.

## Resource policy

History, rendered messages, channels, members, control frames, datagrams, and
worker queues are bounded. The release build uses thin LTO, one codegen unit,
symbol stripping, panic aborts, and the static MSVC C runtime. Actual CPU,
memory, startup, binary-size, and voice-latency figures are release evidence and
must be measured rather than inferred from these choices.
