# Remote session protocol, version 1

How a guest client (web app, mobile app) and a mixer find each other and
talk. Three channels are involved:

| Channel | Between | Carries |
| --- | --- | --- |
| REST API | client and server | Invitations, session data, TURN credentials. See [`openapi.yml`](../apps/server/openapi.yml). |
| Signaling WebSocket | client and server | Presence, and WebRTC negotiation relayed between guest and mixer |
| WebRTC connection | guest and mixer, directly | Audio (Opus) both ways and a data channel for session control |

The server never sees audio. If no direct path exists, the TURN server relays
the encrypted packets; it cannot decrypt them.

## Sequence

1. The studio creates a session and an invitation through the REST API and
   sends the link `https://<server>/j/<token>` to the guest.
2. The guest client calls `GET /api/v1/join/<token>`. If `window` is `open`,
   it lets the guest check microphone and speaker.
3. The guest client opens the signaling WebSocket with its token. The mixer
   opens it with the studio's API key.
4. As soon as both are present, the guest sends an SDP offer. The mixer
   answers. Both exchange ICE candidates as they find them.
5. Audio flows. The mixer reports on-air and recording state over the data
   channel; the guest reports mute.

## Signaling WebSocket

`GET /api/v1/signal?token=<token>&platform=web&version=<client version>` for
guests, `GET /api/v1/signal?key=<API key>&platform=mixer` for the mixer (the
key may be sent as a bearer token instead). `platform` is one of `web`, `ios`,
`android`, `mixer`.

Every message is a JSON text frame with a `type`.

### Server to client

| Type | To | Fields | Meaning |
| --- | --- | --- | --- |
| `hello` | both | `protocol`, `peer_id`, `role`, `ice_servers`, `entitlements`; guests: `studio_online`; mixer: `guests` | Always first. `ice_servers` goes into `RTCPeerConnection` unchanged. |
| `studio_online` | guest | | The mixer connected. Send an offer now. |
| `studio_offline` | guest | | The mixer disconnected. Close the peer connection and wait. |
| `guest_joined` | mixer | `peer_id`, `invite_id`, `guest_name`, `client` | A guest is waiting. Expect its offer. |
| `guest_left` | mixer | `peer_id` | The guest's signaling connection ended. |
| `signal` | both | `from`, `data` | Relayed from the other side. |
| `replaced` | both | | The same invitation (or studio) connected again elsewhere. This connection is closed. |
| `error` | both | `code`, `message` | The connection closes afterwards. `room_full`: the plan's guest limit is reached. |
| `pong` | both | | Answer to `ping`. |

### Client to server

| Type | Fields | Meaning |
| --- | --- | --- |
| `signal` | `data`; mixer only: `to` (a guest's `peer_id`) | Relayed to the other side. A guest's signal always goes to its studio's mixer. |
| `ping` | | Keeps the connection alive through proxies. Send one every 25 seconds. |

### Signal data

`data` is one of:

```json
{ "description": { "type": "offer", "sdp": "..." } }
{ "description": { "type": "answer", "sdp": "..." } }
{ "candidate": { "candidate": "...", "sdpMid": "0", "sdpMLineIndex": 0 } }
```

The guest always makes the offer. It contains one audio track in each
direction and one data channel labeled `control`. After a failed connection
the guest starts over with a new offer; the mixer drops the old connection of
that `peer_id`.

## Data channel `control`

JSON text messages, reliable and ordered.

| Type | From | Fields | Meaning |
| --- | --- | --- | --- |
| `state` | mixer | `on_air` (bool), `recording` (bool) | Sent when the channel opens and whenever either value changes. |
| `mute` | guest | `muted` (bool) | Sent when the channel opens and whenever the guest mutes or unmutes. |

Unknown types must be ignored, so that chat, talkback and the upload of the
guest's local recording can be added without a new protocol version.

## Audio

Opus, 48 kHz. The guest sends mono speech without automatic gain control or
noise suppression; echo cancellation is on unless the guest declared
headphones. The mixer sends each guest a mix-minus: the program without the
guest's own voice.

## Candidates

The mixer adds its host address to the answer. It then asks the STUN server
from `ice_servers` for its public address and sends that as one more
candidate:

```json
{ "candidate": { "candidate": "candidate:... typ srflx ...", "sdpMLineIndex": 0 } }
```

The mixer has no TURN client of its own yet. A guest reaches it directly or
through the guest's TURN relay.

## How the mixer treats guests

Every guest who sends an offer is connected and gets one of 8 slots. Until
the host puts the guest on a channel, the guest hears the whole program and
`on_air` is false: this is the backstage. On a channel, the guest hears the
mix-minus, and `on_air` is true while the channel is unmuted with its fader
up. A new offer from the same invitation replaces the old connection and
keeps the slot.

## Status

Server, guest web app and the mixer's side exist. Not built yet: chat,
talkback, the guest's local recording with upload, and a TURN client in the
mixer.
