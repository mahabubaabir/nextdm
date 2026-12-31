# Browser Extensions

NextDM uses native messaging (`com.nextdm.host`) to connect directly with your browser.

## 1. Register Native Messaging Host
Open **NextDM → Options → Browser** and click **Register Native Messaging Host** (NextDM also auto-verifies manifests on startup).

Supported browsers:
- Google Chrome, Chromium, Brave, Microsoft Edge, Vivaldi, Opera
- Mozilla Firefox

## 2. Install the Extension

### Mozilla Firefox
Install the signed add-on from [Firefox Add-ons (AMO)](https://addons.mozilla.org/en-US/firefox/addon/nextdm-integration/).

For local development: open `about:debugging` → **This Firefox** → **Load Temporary Add-on…** → select `~/.local/share/nextdm/browser-extension/firefox/manifest.json`.

### Chrome / Chromium / Brave / Edge / Vivaldi
1. Open `chrome://extensions`
2. Enable **Developer mode**
3. Click **Load unpacked** and select `~/.local/share/nextdm/browser-extension/chromium`
   (or unzip `dist-chromium/nextdm-chromium-v0.2.6.zip`)

## 3. Using the Extension
- **Automatic download takeover:** Direct file downloads are handed off to NextDM with cookies and `Referer`.
- **Floating video badge:** Appears over video players (including iframes and Shadow DOM players). Right-click or click the chevron to toggle between **Compact** and **Full** styles.
- **Toolbar popup:** Click the NextDM icon to see **Media on this page** — includes master HLS playlists, DASH streams, and paired **Video+Audio** tracks for Bilibili and Meta.
