# Troubleshooting

## Installed new `.deb`, but old version still runs
Check which binaries are first on your `PATH`:
```bash
which nextdm-desktop nextdm-host
```
If they point to `~/.local/bin/` instead of `/usr/bin/`, stale copies are shadowing the `.deb` install (and overwriting your browser manifests back to the old version). Fix:
1. Quit NextDM.
2. Remove `~/.local/bin/nextdm-desktop`, `~/.local/bin/nextdm-host`, and `~/.local/share/nextdm/browser-host/nextdm-native-host`.
3. Launch `/usr/bin/nextdm-desktop` — it will automatically update all native-messaging manifests and `~/.local/share/nextdm/browser-extension/`.
4. Reload the extension in your browser.

## Bilibili returns HTTP 412 Precondition Failed
Bilibili's WAF blocks unauthenticated `yt-dlp`/`curl` page requests. Play the video in your browser, click the **NextDM extension icon**, and download the captured **Video+Audio** paired stream directly.

## Extension shows `!` or isn't connecting
- Verify NextDM is running.
- Check that `"path"` in `~/.config/google-chrome/NativeMessagingHosts/com.nextdm.host.json` (or `~/.mozilla/native-messaging-hosts/com.nextdm.host.json`) points to `/usr/bin/nextdm-host`.
- Ensure the extension has **All sites** permission in Chrome (`chrome://extensions` → NextDM → Details → Site access).

## YouTube extraction fails with JS challenge error
Install `deno` or `node`, or click **Install yt-dlp** in NextDM's Video dialog to fetch the latest standalone `yt-dlp` binary.
