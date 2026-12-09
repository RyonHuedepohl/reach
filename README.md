# Reach

Reach is a peer remote desktop for your own Windows and Mac computers. Each install both listens and dials, so either machine can start a session and view the other. The session is TLS 1.3. The first time a computer connects, the host must press Allow. After that, Reach remembers the peer certificate fingerprint and rejects a different key.

Version 1 discovers peers on the local network with mDNS (`_reach._tcp`, default port 51900). The frames themselves do not contain addresses, so a later internet path only has to deliver the same encrypted byte stream.

Video is JPEG, capped at 2880 pixels on the long side, primary display only. The viewer chooses Smooth, Balanced, Sharp, or Retina. Retina requests the physical pixels of the viewing display and draws them 1:1, so a 2x screen is not given a stretched 1x image. The desktop message already names the codec, so a tighter codec can be added before any internet relay.

## Windows

A firewall prompt is expected the first time Reach listens. Allow it on private networks.

```
cargo run --release
```

A second instance on the same PC needs its own identity directory:

```
cargo run --release -- --data-dir %TEMP%\reach-b --name Second --connect 127.0.0.1:51900
```

Run a release build for capture. Debug builds encode JPEG slowly.

While a desktop is shared, Reach keeps a window on screen that says it is sharing. Stop ends the session. Closing that window also stops sharing. There is no protocol message that hides the indicator.

DXGI Desktop Duplication supplies frames. If the secure desktop (the UAC prompt) takes the output, capture resumes when it returns. Injected input does not reach that secure desktop.

## macOS

Build on the Mac. This repository cannot compile the Mac capture backend on Windows.

```
cargo build --release
codesign --force --deep --sign - target/release/reach
```

The ad-hoc signature lets macOS attach Screen Recording and Accessibility to this binary. Grant both in System Settings, Privacy & Security. Screen Recording is required to capture the display. Accessibility is required to move the pointer and type. If the binary is rebuilt, sign it again and confirm the permissions still point at the new file.

The Mac backend uses ScreenCaptureKit and posts input with CGEvent. The app shows the same sharing indicator as Windows.

## Trust

Each computer generates its own certificate on first launch and stores the private key in the app data directory (`%APPDATA%\reach` on Windows, `~/Library/Application Support/reach` on macOS). mDNS advertises the device id, name, and port. It does not advertise the key.

An unknown peer sees an Allow / Deny prompt and the certificate fingerprint. Allow saves the pin. A later connection must present that same certificate. A mismatched key is rejected and does not get frames.
