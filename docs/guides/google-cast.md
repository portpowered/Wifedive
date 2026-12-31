# Chromecast and Google Cast devices from the command line

The `google-cast` plugin makes every Google Cast device on your network a Port OS device: a Chromecast, a TV with Chromecast built in, or a Cast speaker. Each one is a `speaker` (volume and mute) and a `media-player` (play, pause, stop, and playing a URL). You can then control them with `portos devices control`, from a daemon, or from an AI coding tool through `portos mcp`. Everything stays on your network, except what [a live stream](#show-a-live-stream) needs: the plugin finds devices with mDNS and talks to them directly, never through a Google service.

> **Status (development builds).** The plugin is in this repository (`plugins/google-cast`) and runs with the system Python (3.9 or newer, standard library only). Packaged, signed releases with a managed Python arrive with M6. Until then, install it from a checkout as shown below.

## 1. Install the plugin

From a checkout of this repository, put the plugin and the Port OS Python SDK together in one release directory, then install it:

```sh test
portos init
mkdir cast-release
cp -r plugins/google-cast/. cast-release/
cp -r sdk/python/portos_sdk cast-release/portos_sdk
portos plugin install --from cast-release
```

Development builds run only plugins you allow. In `config/portos.toml`, allow unsigned plugins (or [sign the release](cli.md#plugin-signatures)) and the system Python:

```toml file=config/portos.toml
[plugins]
allow_unsigned = true

[runtimes.python]
allow_system_python = true
```

## 2. Create the instance

There is nothing to pair: Cast devices accept commands from anything on the local network. Write `config/instances.d/cast.toml`:

```toml
schema_version = 1

[instance]
id = "cast"
plugin = "google-cast"
version = "0.1.0"

[config]
```

With an empty `[config]` the plugin finds devices itself. To list devices from the command line first, run `python cast-release/cast_discovery.py`.

| Key | Default | Meaning |
|---|---|---|
| `hosts` | none | Addresses of the devices to use, such as `["192.168.1.30"]` or `["192.168.1.30:8009"]`. When set, the plugin does not look for devices. Use it on networks that block mDNS. |
| `discovery_timeout_ms` | `3000` | How long to wait for devices to answer the mDNS query. |
| `request_timeout_ms` | `5000` | How long to wait for a device. |
| `poll_interval_ms` | `15000` | How often to look for devices and read their state, to pick up changes made elsewhere, such as with a remote or a phone. `0` turns polling off. |
| `close_when_done` | `false` | When a clip started with `play-uri` plays to its end, stop the Default Media Receiver, so a TV goes back to its home screen. See [Going back to the home screen](#going-back-to-the-home-screen). |
| `allow_local_http` | `false` | Let `play-uri` also play a plain `http://` address on your network, given as a private IPv4 address. See [Show a camera](#show-a-camera). |
| `viewer_app_id` | none | The application ID of your live view page. With it, a device with a screen can show a live WebRTC stream. See [Show a live stream](#show-a-live-stream). |
| `viewer_stun` | none | STUN servers the live view page uses, such as `["stun:stun.cloudflare.com:3478"]`. Needed for a stream from outside your network. |

## 3. Control your devices

```sh
portos devices list
portos devices show "Living Room TV"
portos devices control "Living Room TV" speaker set-volume --body '{"volume": 20}'
portos devices control "Living Room TV" speaker set-mute --body '{"mute": true}'
portos devices control "Living Room TV" media-player pause
portos devices control "Living Room TV" media-player play-uri --body '{"uri": "https://example.com/song.mp3", "title": "A song"}'
```

Without a daemon, each command starts the plugin, finds the devices, runs and stops again, which takes a few seconds. Run `portos daemon` to keep it warm.

| Interface | Messages (body) | Attributes |
|---|---|---|
| `speaker` | `set-volume` (`{"volume": 0-100}`), `adjust-volume` (`{"volumeDelta": -100-100}`), `set-mute` (`{"mute": true}`) | `volume` (percent), `muted` |
| `media-player` | `play`, `pause`, `stop`, `play-uri` (`{"uri": "https://...", "title"?, "sourceType"?: "FILE" or "LIVE_STREAM", "offsetInMilliseconds"?}`) | `playback-state` (`PLAYING`, `PAUSED`, `STOPPED`, `LOADING`), `now-playing` (`active`, and the app, title and position when something plays) |

- `play`, `pause` and `stop` act on whatever is playing, also when it was started from a phone. `play` and `pause` with nothing playing fail with `CONFLICT` and send nothing; `stop` with nothing playing succeeds. `stop` on an app that plays nothing, such as a game, closes the app.
- `play-uri` starts Google's Default Media Receiver on the device and plays the URL in it. The URL must be `https://` (unless `allow_local_http` is set) and must not carry a user name or password. The device fetches it itself, so it must be reachable from the device. It plays until it ends or you `stop` it, which closes the Default Media Receiver. Once it has ended, the device reports `STOPPED`, and the Default Media Receiver stays on its idle screen until you `stop` it, unless `close_when_done` is set.
- `play-uri` also plays a video stream on a device with a screen: HLS (an address whose path ends in `.m3u8`), DASH (`.mpd`) or a file such as `.mp4`. For a live one, add `"sourceType": "LIVE_STREAM"`. The kind is taken from the end of the path; an address with no known ending is loaded as MP3 audio. The server of an HLS or DASH stream must allow requests from other sites (CORS), or the Default Media Receiver refuses it.
- A device with a fixed volume, such as one connected to an amplifier over optical, has no `speaker` interface.

### Going back to the home screen

When a clip started with `play-uri` ends, the Default Media Receiver stays on its idle screen, and a TV shows that until you `stop` it. With `close_when_done = true` in the instance's `[config]`, the plugin does that for you: when the clip plays to its end, it stops the Default Media Receiver, as `stop` does, and the TV goes back to its home screen a moment later. The device then reports `STOPPED` and nothing playing. In `config/instances.d/cast.toml`:

```toml
schema_version = 1

[instance]
id = "cast"
plugin = "google-cast"
version = "0.1.0"

[config]
close_when_done = true
```

While the clip plays, the plugin keeps a connection to the device open and watches the clip, one clip at a time on each device. It stops only a Default Media Receiver that it launched itself, and only when the clip it loaded plays to its end. It stops watching, without stopping anything, when:

- the clip is cancelled, interrupted or fails instead of playing to its end;
- another app, or someone else's cast, takes over the device;
- you `pause`, `stop` or `play-uri` again through the plugin (a new `play-uri` watches the new clip);
- the device goes off the network;
- the clip's length plus ten minutes has passed, or an hour for a clip of unknown length, such as a live stream;
- the plugin stops.

The connection exists only while the plugin runs, so use it with `portos daemon`: a one-off `portos devices control` stops the plugin when it returns.

 a Chromecast or Google TV Streamer is a `STREAMING_DEVICE`, a device with video out (a TV with Chromecast built in) a `TELEVISION`, and anything else a `SPEAKER`. Port OS Cloud uses it when you share the instance. A device given in `hosts` is always a `SPEAKER`, because only mDNS says what it is.

A device's ID comes from its Cast ID, for example `cast/5fbcb5064e9bb44467f9b9657e048126`. It stays the same when the device gets a new IP address. A device that stops answering is listed as `unavailable`; a device that answered once stays listed until the daemon restarts, because mDNS answers are easily lost on Wi-Fi.

From an AI coding tool, add `portos mcp` as described in the [CLI guide](cli.md#use-from-an-ai-coding-tool-portos-mcp); the devices appear to it as devices.

### Show a camera

`wifedive stream` turns a Ring camera's live picture into an HLS stream on your network, which Google's own Default Media Receiver plays. It needs no Google developer account and no page of ours. The picture is some seconds behind, and has no sound.

1. Set `allow_local_http = true` in the instance's `[config]`: the stream is plain HTTP, from this computer to the device.
2. Start the stream, with the camera's endpoint ID and the Chromecast's address. It prints one line of JSON with the stream's `url` when it is ready, and goes on until Ctrl-C, or for an hour at most (`--seconds`):

   ```sh
   wifedive stream --endpoint-id "$RING_ID" --to 192.168.1.30
   ```

   Some Chromecasts play 720p at most, and refuse a larger picture with `LOAD_FAILED`. A Ring camera can send 1080p. Add `--max-size 1280x720` to have this computer scale it down, which costs some processor time: run a release build (`cargo build --release -p skydive-cli`), as a debug one may not keep up.

3. In another terminal, play that address:

   ```sh
   portos devices control "Living Room TV" media-player play-uri --body '{"uri": "http://192.168.1.20:52100/SECRET/live.m3u8", "title": "Front door", "sourceType": "LIVE_STREAM"}'
   ```

`stop` the media player when you are done, then the stream. Only the address given with `--to` is answered, and the URL has a random part that is new each time. The picture is not encrypted between the computer and the Chromecast, so use this only on a network you trust. macOS may ask whether `wifedive` may accept incoming connections. Nothing is written to disk, and the camera is only watched: it is not moved, and its speaker is not used.

### Show a live stream

A Chromecast can open a web page of ours and play a WebRTC stream in it, such as a droid's live view, with less delay than a video URL. The page is `viewer/index.html` in the plugin. A Chromecast opens only pages registered with Google, so this needs a one-time setup:

1. Host `viewer/index.html` where the Chromecast can load it. While you test, plain HTTP on your own network works, for example `python3 -m http.server 8010 --directory plugins/google-cast/viewer` on a computer whose address stays the same. A published application needs `https://`.
2. In the [Google Cast SDK Developer Console](https://cast.google.com/publish), add a **Custom Receiver** with the page's address, and note its application ID. Google charges a one-time $5 for the developer account. You do not need to publish the application to use it on your own devices.
3. In the same console, add your Chromecast by its serial number. After about 15 minutes, when it says it is ready for testing, restart the Chromecast.
4. Set `viewer_app_id` to the application ID in the instance's `[config]`.

A device with a screen then has the `rtc-viewer` interface, in the mode where the device makes the offer (`ENDPOINT_OFFER`):

| Message (body) | What it does |
|---|---|
| `view-session-for-answer` (`{"viewId", "title"?, "maxDuration"?}`) | Opens the page, in place of whatever the device shows, and answers `viewing-offer-generated` with the page's SDP offer: H.264 video and Opus audio, both only received. |
| `complete-viewing-with-answer` (`{"viewId", "answer": {"format": "SDP", "value"}}`) | Gives the page the sender's answer, within 30 seconds of the offer. The stream then plays. |
| `stop-viewing` (`{"viewId"}`) | Closes the page if it shows that view. |

The attribute `viewing-state` says whether a view is `IDLE`, `CONNECTING` or `PLAYING`. The page closes itself, and the TV goes back to its home screen, when no answer or picture comes, when the connection is lost, or after `maxDuration` seconds (an hour at most).

The media goes from the sender to the Chromecast directly. A sender outside your network, such as a hosted droid, has to know your network's public address: set `viewer_stun`, and the page asks those servers for it. That is the only thing here, besides the page and Google's Cast library that it loads, that leaves your network. The `viewing-ended` event, data channels and offers made by the sender are not supported.

A device given in `hosts` is assumed to have a screen when `viewer_app_id` is set.

## Troubleshooting

The plugin's typed errors are in the [error reference](../reference/errors.md#google-cast).

| What you see | Why | What to do |
|---|---|---|
| No Cast devices in `portos devices list`, and the instance is `degraded` | No device answered the mDNS query. Some routers and guest networks block it, and a VPN can take the query to another network. | Check that the computer is on the same network as the devices, then set `hosts`. |
| Exit code 1, `DEVICE_UNREACHABLE` | The device is off, asleep without network standby, or changed its address. Nothing was sent. | Turn it on. With `hosts`, check the address. |
| Exit code 7, `NO_MEDIA_SESSION` | `play` or `pause` with nothing playing. | Start something first, or use `play-uri`. |
| Exit code 6 | The device stopped answering after it received the command. It may have acted. | Check with `portos devices show` before retrying. |

| Exit code 1, `LAUNCH_ERROR`, for a live view | The Chromecast does not know the application ID: it is wrong, or the Chromecast is not registered or was not restarted since. | Check both in the Cast console, then restart the Chromecast. |

## Limits

- Volume and mute are the device's own. A TV that sends its sound to a sound bar over HDMI-CEC may show a volume that does not change what you hear.
- Groups of Cast speakers are not exposed yet; each device is its own Port OS device.
- Cast devices present their own certificate, which no public authority signs. The connection is encrypted, but anything on your network that answers on a device's address is believed. That is the same trust every Cast sender on a home network has.
