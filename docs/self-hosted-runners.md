# Self-hosted CI runners (tiinno org)

Runners registered to the `tiinno` org serve every repo in it (private repos only: the Default
group does not allow public ones). Jobs on them cost no GitHub Actions minutes.

| Runner | Machine | Labels | Status |
|---|---|---|---|
| `tiinno-org-mac` | this Mac, `~/tiinno-org-runner-mac`, launchd service | `self-hosted, macOS, ARM64, tiinno-mac` | in use by `build.yml` |
| `tiinno-org-win` | leo (Windows x64), `C:\tiinno-runner`, Windows service | `self-hosted, Windows, X64, tiinno-windows` | in use by `build.yml` |
| `tiinno-org-linux` | dev server `tiger-linux` (Ubuntu 24.04 x64), `~/tiinno-org-runner-linux-1`, systemd service | `self-hosted, Linux, X64, tiinno-linux` | in use by `build.yml` |

Runner version 2.339.0. A registration token is valid for one hour; get one on a machine with
`gh` logged in as an org admin:

```sh
gh api -X POST orgs/tiinno/actions/runners/registration-token --jq .token
```

or from https://github.com/organizations/tiinno/settings/actions/runners/new.

## Setting up another machine

### Windows x64 (PowerShell as Administrator)

The build also needs the Visual Studio C++ Build Tools ("Desktop development with C++") and
WebView2 (preinstalled on Windows 10/11). Node and Rust are installed by the workflow.

```powershell
mkdir C:\tiinno-runner; cd C:\tiinno-runner
Invoke-WebRequest -Uri https://github.com/actions/runner/releases/download/v2.339.0/actions-runner-win-x64-2.339.0.zip -OutFile runner.zip
if ((Get-FileHash runner.zip -Algorithm SHA256).Hash.ToUpper() -ne '49e22434985b55afba13e17301bdb2a67eee043f5528f65f261a6e7dda2bfded'.ToUpper()) { throw 'Checksum mismatch' }
Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory("$PWD\runner.zip", "$PWD")
.\config.cmd --unattended --url https://github.com/tiinno --token <TOKEN> --name tiinno-org-win --labels tiinno-windows --runnergroup Default --work _work --runasservice
```

### Linux x64 (Ubuntu/Debian)

```sh
sudo apt-get install -y build-essential curl libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf libssl-dev libdbus-1-dev
mkdir ~/tiinno-runner && cd ~/tiinno-runner
curl -sSfLo runner.tar.gz https://github.com/actions/runner/releases/download/v2.339.0/actions-runner-linux-x64-2.339.0.tar.gz
echo "f0838d46be1acab720e7d01fdb60ff7b3b5b6c763c3de9d045aadfcbbb4a1599  runner.tar.gz" | sha256sum -c
tar xzf runner.tar.gz && rm runner.tar.gz
./config.sh --unattended --url https://github.com/tiinno --token <TOKEN> --name tiinno-org-linux --labels tiinno-linux --runnergroup Default --work _work
sudo ./svc.sh install && sudo ./svc.sh start
```

## Removing a runner

```sh
./svc.sh stop && ./svc.sh uninstall   # Windows: the service is removed by config.cmd remove
./config.sh remove --token "$(gh api -X POST orgs/tiinno/actions/runners/remove-token --jq .token)"
```

`stockgogo-lenovo-ci` (Linux x64) is still registered to the `stockgogo-api` repo only and was
offline when checked; re-registering it at org level would let it serve every tiinno repo.
