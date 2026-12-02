# blackthorn apps

The hub's web UI in an app, for Windows, macOS, Linux, Android and iOS,
built with [Tauri](https://tauri.app). The app asks for your hub's address
once (it keeps the last few), then opens it: chats, approvals, the map,
just as in a browser, with an icon of its own and its own window. On a
computer the **Hub** menu changes the hub or reloads.

Nothing about the hub changes: you sign in on its own page (a password and
a code, or a passkey where the system's web view offers them), and the
hub's pages get no access to the app or the device.

**The certificate.** The device must trust the hub's HTTPS certificate:
on a tailnet, `tailscale cert` gives one every device trusts; otherwise
install the hub's CA (Settings › HTTPS on the hub) on the device. Android
also refuses plain `http://`.

## Builds

The *Apps* workflow builds them on every change to `apps/` and on each
release, as that run's artifacts:

| Artifact | What |
|---|---|
| `blackthorn-app-linux` | `.deb`, `.rpm`, `.AppImage` |
| `blackthorn-app-windows` | `.msi` and the `-setup.exe` installer |
| `blackthorn-app-macos` | `.dmg` / `.app` for Apple silicon and Intel (not notarized: open it with right-click › Open the first time) |
| `blackthorn-app-android` | a debug-signed `.apk` for 64-bit ARM phones (allow installing from this source) |

The builds are not signed with a publisher's certificate yet.

## Building it yourself

Rust, Node.js and Tauri's [prerequisites](https://tauri.app/start/prerequisites/), then in
`apps/src-tauri`:

```sh
npx @tauri-apps/cli@2 icon ../icon.svg     # the icons, from icon.svg
npx @tauri-apps/cli@2 dev                  # try it
npx @tauri-apps/cli@2 build                # this computer's installers
```

Android (the SDK, NDK and Java 17): `npx @tauri-apps/cli@2 android init`,
then `android build --apk`. iOS (a Mac with Xcode, and an Apple developer
team for a device): `npx @tauri-apps/cli@2 ios init`, then `ios build`, or
`ios dev` for the simulator.
