# How the Port OS Cloud connection works

This page explains what happens between this computer and Port OS Cloud: how the link is made and kept, how a command from Port OS Cloud reaches a device, and what goes back. To set it up, follow [Connect to Port OS Cloud](../guides/connect-to-port-os.md).

> **Status (development builds).** The link, the gateway connection and remote commands are tested against a local stand-in for Port OS Cloud. The parts that are not there yet are listed at the end.

## The pieces

```text
  Port OS Cloud                                     this computer
  -------------                                     -------------
  token service  <--- device code, tokens, -------  portos cloud link
  (auth_url)          refresh, revoke (HTTPS)       device client (daemon or app-server)
                                                        |
  device gateway ---- commands (WebSocket) ------->     |   one route's lane -> policy -> plugin worker
  (gateway_url)  <--- "ping" / "pong" -------------     |                                     |
                                                        |   <------------- result ------------+
  REST API       <--- POST /messages: replies -----     |
  (api_url)           and events (HTTPS)                v
```

The three addresses are the `[device_client]` keys in the [configuration reference](../reference/config.md). Each must be `https://` or `wss://`, except on a loopback address for testing.

Only a long-running runtime holds the connection: the daemon, or a program embedding `portos app-server`. One-shot commands never connect, because the gateway keeps one connection per link and a second one would replace the daemon's. Local control never waits for the connection, and the connection never starts or stops plugin workers.

## Linking with a device code

`portos cloud link`, or `cloud/link` in the [local API](../reference/local-api.md#methods), runs the OAuth device authorization grant (RFC 8628):

1. Port OS makes a new Ed25519 key for this link.
2. It asks `{auth_url}/auth/device-authorization` for a code, sending the desktop client ID (`port1/systems/zero/oauth-clients/desktop`), the key's public half, the scopes `endpoint:read endpoint:write message:read message:send`, and `api_url` as the resource the tokens are for (RFC 8707).
3. You approve the code in a browser.
4. Meanwhile Port OS polls `{auth_url}/auth/token` at the interval the service gives (5 seconds if it gives none, never slower than 60), and 5 seconds slower each time it is told `slow_down`. A decline ends with [`LINK_DENIED`](../reference/errors.md#link_denied), an expired code with [`LINK_EXPIRED`](../reference/errors.md#link_expired).

Every request to the token service carries a DPoP proof (RFC 9449): a short token signed with the link's key that names the HTTP method, the URL, a fresh ID and the key's thumbprint. The tokens are bound to the key, so a copied refresh token is of no use without it. Access tokens are sent to the gateway and the API as plain Bearer tokens. Port OS follows no redirects from the token service, because a proof is valid only for the URL it names.

## The stored grant

The link is stored in `private/cloud/grant.json` in the home: the access token, the refresh token, the expiry, the granted scope and the DPoP key. The file is replaced atomically and is mode `0600` on Unix. It is a plain file until operating-system key stores are supported, so treat `private/` like a password. `portos cloud status` and `portos doctor` never print a token.

## Token refresh

Every part of Port OS that needs an access token gets it from one owner, so a refresh token is spent once even when several requests are rejected at the same moment.

- The token is refreshed 60 seconds before it expires.
- When the gateway rejects a token (HTTP 401, or close code 4401), it is refreshed, unless another request already replaced it.
- If the refresh reply has no new refresh token, the old one is kept. The new grant is kept in memory even if saving it fails, because the old refresh token may already be spent.
- If the token service answers `invalid_grant`, or the access token expired and there is no refresh token, the link is removed from the home. Requests fail with [`GRANT_REVOKED`](../reference/errors.md#grant_revoked) and the connection shows `revoked`.

## Sharing instances

A new link shares nothing. `portos cloud publish <instance>` sets `[cloud] publish = true` in that instance's file, and a running daemon applies it before the command returns. See [choosing what Port OS Cloud can reach](../guides/connect-to-port-os.md#choose-what-port-os-cloud-can-reach).

Publishing is a local rule that this computer checks on every remote command. While connected, the published instances' routes are also declared to Port OS Cloud, so they appear there as devices of this computer; see [replies and events](#replies-and-events).

## Pairing

A link only signs this computer in. Before the first connection, the client pairs the link with Port OS Cloud's Port OS Device plugin (`[device_client] device_plugin_id`), the plugin that takes devices which declare their own routes:

1. It posts `{api_url}/plugin-auth-code-exchanges` with the access token as a Bearer token and `{principalId: "~self", pluginId, pluginAuthenticationData: {deviceId, deviceName, model}}`. `deviceId` is the installation ID, `deviceName` the computer's host name (at most 64 characters, left out when there is none) and `model` is `Port OS Desktop`. The `Idempotency-Key` is made from the link's key, so a retry is applied once and a new link pairs anew.
2. It refreshes the token. Only the refreshed token carries the auth link the gateway and `POST /messages` need.

Pairing runs again only while the access token has no auth link, so a paired link is never paired twice. Pairing again with the same installation ID returns the same auth link. A 409 means an exchange is in flight, or this sign-in is bound to an auth link already; it is followed by the refresh, which shows whether the sign-in has one. A refusal ([`PAIRING_REFUSED`](../reference/errors.md#pairing_refused)), or a refreshed token that has no auth link or names another one than the exchange returned ([`PAIRING_INCOMPLETE`](../reference/errors.md#pairing_incomplete)), stops the connection as `refused`; no network or a server error is retried after a wait. With `device_plugin_id = ""` there is no pairing.

## The gateway connection

While the home is linked and `[device_client] enabled = true`, the runtime opens a WebSocket to `gateway_url`. `{authLinkId}` in the URL is replaced by the auth link named in the access token (its `https://portpowered.com/auth-link` claim), and the access token goes in the `Authorization` header.

- If the access token names no auth link even after [pairing](#pairing), the connection is `refused` without dialling.
- Every 45 seconds the client sends the text `ping`; the gateway answers `pong`. Nothing else goes up the socket.
- A command frame may be at most 64 KiB.
- When `[device_client]` changes or the link changes, a running daemon starts, stops or restarts the connection to match. It follows the configuration the runtime has accepted: an edit that leaves `portos.toml` invalid is rejected like any other bad edit, and the connection keeps going with the last valid settings.

## Remote commands

A command arrives as a text frame `{header: {namespace, name, version: "1.0", id}, body, context: {deviceId}}`. Frames with another version, without an ID, or for a namespace that is not a Port OS capability interface are dropped. `context.deviceId` must be a local route ID exactly; a display name is refused, because names can change.

A command then takes the same path as a local one:

1. **Replay check.** The command's ID is recorded as started in `private/cloud/replay.json` before it runs. A repeat of a finished command gets the recorded result and does not run again. A repeat of one still running gets [`DUPLICATE_COMMAND`](../reference/errors.md#duplicate_command). A repeat of one that was running when the runtime stopped gets `OUTCOME_UNKNOWN` with the reason [`INTERRUPTED`](../reference/errors.md#interrupted), because it may have acted. Records are kept for 24 hours, up to 1024 commands; a result over 64 KiB is not kept.
2. **The route's lane.** Commands to one route run one at a time, local and remote alike, in the order they arrive. Commands to different routes run in parallel. When a command's turn comes, its route is looked up again, so it goes to the current worker or fails without reaching any.
3. **Policy, with the cloud origin.** The instance must be published and `[device_client] enabled` must be true. A desktop plugin, such as computer use, also needs `[desktop] enabled` and `[desktop] remote_control`. Otherwise the command fails with `DENIED` and the plugin never sees it. See [policy](../guides/cli.md#policy).
4. **Dispatch** to the plugin worker. It is never retried. If the worker stops while the command runs, the result is [`OUTCOME_UNKNOWN`](../reference/errors.md#outcome_unknown).

A command keeps running if the connection drops meanwhile. Its result is recorded, so a repeat of the command gets it.

## Replies and events

Replies do not go up the socket, because the gateway accepts only `ping` from a device today. Everything the computer tells Port OS Cloud is posted to `{api_url}/messages` with the access token and an `Idempotency-Key`, so a repeated post is applied once. A post is tried up to three times when there is no answer or a server error; a 4xx answer is final. A message over 8 MiB is dropped.

Each message is a Port OS message for a route, `{header: {namespace, name, version: "1.0"}, target: {type: "ROUTE", value}, context?: {correlationToken}, payload}`. This is the contract of Port OS Cloud's Port OS Device plugin, which takes devices that declare their own routes:

| What | Message | `target.value` |
|---|---|---|
| A command's reply, when the plugin answered with a message (such as `snapshot/get-snapshot-response`) | That message | The route |
| A command's reply, when the plugin answered with none | `control-routes-provider/attribute-report` of the command's interface: its state, read from the plugin after the command | The route |
| A command's failure | `control-routes-provider/error-dispatch`, `{error: {type, family, code, message}}` | The route |
| State | `control-routes-provider/attribute-report`, one attribute per message | The route |
| The shared routes | `route-discovery/route-discovery-report`, `{routes: [...]}` | The installation ID |

A reply carries `context.correlationToken`, the command's ID, and its `Idempotency-Key` is made from it. A reply to a command from an earlier connection is not sent. Port OS Cloud takes only a response the command declares, so there is no plain acknowledgement: a successful `speaker/set-volume`, for example, is answered with the route's `volume` and `muted`, and `media-player/pause` with its `playback-state` and `now-playing`. Only the attributes of the command's own interface are in it. When the plugin cannot be asked after the command, the last values it reported are sent. In a failure, `type` and `family` are Port OS Cloud's dispatch error kinds, such as `ENDPOINT_UNREACHABLE` and `ENDPOINT_UNAVAILABLE` for `UNAVAILABLE`, and `code` is the local error's reason, or its type when it has none, such as `DEVICE_UNREACHABLE`.

Events wait in the outbox, `private/cloud/outbox.json`:

- **Bounded.** At most 1024 events and 1 MiB. Each event expires after 24 hours.
- **Persisted.** The file is written before an event is accepted, so waiting events survive a restart.
- **Coalescing.** A new value of an attribute replaces the value still waiting for that route and attribute, and a new declaration of the routes the one still waiting. When the outbox is full, the oldest attribute values are dropped first. Important events and declarations are never dropped to make room: queuing one into a full outbox fails with [`OUTBOX_FULL`](../reference/errors.md#outbox_full).
- **Sent in order.** Waiting events are sent oldest first as soon as the connection opens, then as they arrive. An event leaves the outbox once the API has answered. If the API does not answer, the event stays, and the client reconnects after a wait and tries again.

What goes into the outbox is what this computer shares. Only routes of instances published with `[cloud] publish` whose worker runs are sent.

**The routes are declared** each time the connection comes online and whenever they change, as one route-discovery report for this computer, its installation ID. A route left out of a later declaration is not removed from Port OS Cloud. Each route is declared in a profile of the Port OS Device plugin, which says what kinds of devices and which capability interfaces Port OS Cloud takes:

| Profile | Kinds (`ontologicalTypes`) | Interfaces |
|---|---|---|
| `computer` | `COMPUTER`, `LAPTOP` | `snapshot`, `computer-use`, `rtc-session`, `connectivity` |
| `media` | `SPEAKER`, `TELEVISION`, `STREAMING_DEVICE`, `MUSIC_SYSTEM`, `SCREEN` | `speaker`, `media-player`, `connectivity` |
| `printer` | `PRINTER` | `printer`, `connectivity` |

The route's own kinds pick the profile, or else its interfaces. A route that fits no profile, such as a light, is not declared. Only the profile's interfaces are declared, with no list of messages or attributes, so Port OS Cloud takes everything the profile has for them. The route's name is its display name, and the manufacturer and model the plugin reports go along, so two entries for one device (a TV through its Chromecast and through another provider, for example) can be told apart; nothing matches on them. A declaration carries at most 32 routes, the most Port OS Cloud takes; any more shared routes are left out, with a warning in the log.

The route's MAC addresses (`macAddresses`) are not declared yet: Port OS Cloud does not take them, so a device that two plugins report (a TV through its Chromecast and through AirPlay, for example) appears there twice.

Port OS Cloud takes route IDs of letters, digits, `.`, `_`, `:` and `-`, at most 128 characters. A route is known there by its local route ID when that fits, and otherwise, as for a Cast device (`cast/...`), by `h:` and 40 hex digits of the local route ID's SHA-256 digest. Either stays the same as long as the local route ID does. Commands from Port OS Cloud name the route by this ID, and its replies and state go to it.

**Their state** is sent for the declared interfaces only. An attribute goes up when it is one of the interface's attributes in the Port OS catalog: `volume` or `speaker/volume` of `speaker`, for example. A value that is not an object is sent as `{"value": value}`. Other attributes are the plugin's own and stay on the computer.

- **On connect**, and when the declaration changes, the last known values of every declared route, so Port OS Cloud starts from the current state.
- **On change**, each value a plugin reports with `attributes/changed`.

Every attribute carries `sampledAt`: the time (RFC 3339, UTC) the computer got that value from the plugin. That is when the plugin listed the route or reported the change, so a value sent on connect keeps the time it was read, not the time it was sent. A command's reply carries the time its state was read after the command.

## Reconnecting and close codes

| What happened | What the client does | `connection` |
|---|---|---|
| No network, TLS failure, no answer within 10 seconds, HTTP 5xx, the socket dropped, or close code 4503 (retry later) | Waits, then tries again | `offline` |
| HTTP 401 when connecting | Refreshes the token; the first time, tries again at once | `connecting` |
| Close code 4000: the gateway ends every connection after at most an hour | Reconnects at once | `connecting` |
| Close code 4401: token no longer accepted | Refreshes the token and reconnects; stops after three in a row | `refused` after three |
| Close code 4403, or HTTP 4xx other than 401 when connecting | Stops | `refused` |
| Close code 4409: another connection for the same link replaced this one | Stops | `refused` |
| The token service says the link is revoked | Removes the link and stops | `revoked` |

The wait before a retry is random, between half and all of a ceiling that starts at one second and doubles after each failure, up to a minute. It starts again from one second after a successful connection. A connection that stopped as `refused` or `revoked` stays stopped until the settings or the link change, or the daemon restarts. The `connection` values are described in [checking the link](../guides/connect-to-port-os.md#check-the-link).

## Unlinking and revocation

`portos cloud unlink`, or `cloud/unlink` in the local API:

1. Abandons a link still waiting for approval.
2. Stops taking remote commands. Commands already running finish.
3. Asks `{auth_url}/auth/revoke` (RFC 7009) to revoke the refresh token, which revokes the whole grant. `revokedAtServer` is `true` only if the token service answered HTTP 200.
4. Removes the grant and the waiting events from the home, whether or not Port OS Cloud confirmed.
5. Closes the connection.

Local devices keep working. See [unlink](../guides/connect-to-port-os.md#unlink) for what to do when `revokedAtServer` is `false`.

If the computer is removed from your account on the Port OS website instead, this computer finds out at its next token refresh: the link is removed and the connection shows `revoked`.

## Not there yet

- Renaming a paired computer. Pairing sends the name once.
- Profiles for other kinds of devices, such as lights.
- Messages from the device over the socket. Replies use `POST /messages` only.
- Uploading pictures separately from the reply. A picture goes up inline, in the reply, and Port OS Cloud turns it into the URL or bytes the caller asked for. See [computer use](computer-use.md#snapshots-and-media).
- Keeping the link in the operating system's key store.
