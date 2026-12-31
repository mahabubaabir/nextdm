# Installation

## Linux (Linux Mint / Ubuntu / Debian)

### Option 1 — APT Repository (Recommended)
```bash
echo "deb [arch=amd64 trusted=yes] https://raw.githubusercontent.com/mahabubaabir/nextdm/main/packaging/apt stable main" | sudo tee /etc/apt/sources.list.d/nextdm.list
sudo apt update
sudo apt install next-dm
```
Future updates arrive automatically through `sudo apt update && sudo apt upgrade` (or Linux Mint's system Update Manager).

### Option 2 — Direct `.deb`
Download `NextDM_0.2.6_amd64.deb` from [GitHub Releases](https://github.com/mahabubaabir/nextdm/releases/latest):
```bash
sudo dpkg -i NextDM_0.2.6_amd64.deb
```

### Optional Media Helpers
For high-resolution video extraction and stream merging (YouTube, Bilibili, HLS/DASH):
```bash
sudo apt install yt-dlp ffmpeg nodejs
```
You can also click **Install yt-dlp** directly inside NextDM's Video dialog.

## Windows (10 / 11)
- **Setup Installer:** `NextDM_0.2.6_x64-setup.exe`
- **Portable:** `NextDM_0.2.6_x64_portable.exe`

Both are available on the [latest release page](https://github.com/mahabubaabir/nextdm/releases/latest).
