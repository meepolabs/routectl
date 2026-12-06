# The install script

`install.sh` installs the routectl release binary for the machine it runs on.
Every release publishes it as an asset, so this command always runs the
latest release's copy:

```sh
curl -q --proto '=https' --tlsv1.2 -fsSL https://github.com/meepolabs/routectl/releases/latest/download/install.sh | sh
```

The address above, the two environment variables and the two check lines
below are public and permanent. Users copy them into scripts and docs, so a
change to any of them breaks installs we never see.

## The files

| File | What it does |
|---|---|
| `install.sh` | POSIX sh, needs only curl and sha256sum or shasum. Reads `SHA256SUMS` from the release, picks the one line for this platform by exact asset name, downloads that binary, checks its checksum, checks the signature on `SHA256SUMS` when cosign v3.1.3 or later (v2.6.5 or later on 2.x) is installed, runs the binary's `--version`, then moves it into place |
| `install.test.sh` | Behavior test. Runs `install.sh` under `sh` against `file://` stages of fake binaries, with stub `uname` and `cosign` on a PATH it builds itself. No network, no docker. CI runs it in the internal-ids job, and the release workflow runs it in its validate job before anything is built |

## Environment variables

| Variable | Default | Meaning |
|---|---|---|
| `ROUTECTL_INSTALL_DIR` | `$HOME/.local/bin` | Absolute path of the directory to install into. Created if missing |
| `ROUTECTL_INSTALL_BASE_URL` | `https://github.com/meepolabs/routectl/releases/latest/download` | Where `SHA256SUMS` and the binaries are read from. Only `https://` and `file://` are accepted. When set, the script prints it on its first line. It never turns a check off |

## Output

Every successful run prints the platform, the version and these two lines:

```
checksum: verified
signature: verified with cosign
```

The second line reads `signature: not checked (cosign not installed)` when
cosign is not on PATH. A cosign that fails to verify stops the install.

The signature check needs cosign v3.1.3 or later, or v2.6.5 or later on 2.x.
Older versions have a known verification bypass (GHSA-fx35-mq7g-6g98), so
the script does not run them. It installs on the checksum alone and prints:

```
signature: not checked (cosign <version> has a known verification bypass; upgrade to v3.1.3 or later)
```

A pre-release of v3.1.3 or v2.6.5 counts as older. When the script cannot
read the version from `cosign version`, the line reads
`signature: not checked (cosign version unknown)`.

## What the script never does

- It never uses sudo and never edits a shell startup file. When the install
  directory is not on PATH it prints the line to add.
- It never runs a downloaded binary before the checksum (and, with cosign,
  the signature) has passed.
- It never stops or restarts a running routectl. A running copy keeps its
  version until it is restarted, and a rerun says so.
- Every function is defined before `main "$@"` on the last line, so a
  download cut short runs nothing.

## Platforms

Linux x86_64 and aarch64 (glibc 2.35 or later; musl is not supported) and
macOS on Apple silicon. Any other platform is refused before anything is
downloaded. Windows users download `routectl-<version>-windows-x86_64.exe`
from the release page.

## Run the test

```sh
bash scripts/install/install.test.sh
```
