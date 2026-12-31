# Update or uninstall routectl

This page shows how to move to a newer routectl, for each way of installing it, and how to remove routectl
together with everything it wrote. It starts from a working install; to install, see
[Install](../README.md#install).

## Before you start

Find out how routectl was installed. This prints the file your shell runs:

```bash
command -v routectl
```

| The path | Installed with |
|---|---|
| `~/.local/bin/routectl`, or the folder you set in `ROUTECTL_INSTALL_DIR` | The install script |
| A path inside your Homebrew folder | Homebrew |
| `~/.cargo/bin/routectl`, or `$CARGO_HOME/bin/routectl` | cargo binstall |
| A path that ends in `target/release/routectl` | A source build |
| On Windows, wherever you saved the `.exe` | A download |

`routectl --version` prints the version of that file.

## 1. Update

**The install script.** Run the install command again:

```bash
curl -q --proto '=https' --tlsv1.2 -fsSL https://github.com/meepolabs/routectl/releases/latest/download/install.sh | sh
```

It checks the download as it did the first time and replaces the file. The output includes:

```
Installed routectl <version> to /home/user/.local/bin/routectl
A routectl that is already running keeps its old version until you restart it.
```

If you installed into another folder, set `ROUTECTL_INSTALL_DIR` to that folder again. Without it the new
copy goes to `~/.local/bin` and the old one stays where it is.

**Homebrew.**

```bash
brew upgrade meepolabs/tap/routectl
```

**cargo binstall.** Run the install command again:

```bash
cargo binstall --git https://github.com/meepolabs/routectl routectl-cli
```

The cargo-binstall README says: "you can upgrade crates explicitly by running `cargo binstall` again".
([cargo-binstall](https://github.com/cargo-bins/cargo-binstall), read 2026-12-08.)

**A Windows download.** Download the new `routectl-<version>-windows-x86_64.exe` from the
[releases page](https://github.com/meepolabs/routectl/releases/latest). Stop routectl, put the new file in
the place of the old one, and start routectl again.

**A source build.** In your clone:

```bash
git pull
cargo build --release
```

The binary is `target/release/routectl`, as before.

## 2. Restart routectl

An update replaces the file on disk. A routectl that is already running keeps running the old version until
you restart it. Until then:

- The running copy answers requests as before.
- Commands you type, such as `routectl usage` and `routectl doctor`, already run the new version.

To see which version is running:

```bash
curl http://127.0.0.1:8787/health
```

```
{"status":"ok","version":"<version>"}
```

Compare it with `routectl --version`. The Config view of the dashboard shows the running version too.

Restart it the way you started it:

| Started | Restart |
|---|---|
| In a terminal | Press Ctrl+C, then run `routectl serve` again. |
| As a systemd user unit | `systemctl --user restart routectl` |
| With `brew services` | `brew services restart routectl` |

When it is told to stop, also by Ctrl+C, routectl lets the requests in progress and the renewal of a stored
login finish, for at most 20 seconds together (a limit built into routectl). So a stop can take up to 20
seconds although no request is open. It then finishes its own open work, writes the last usage records, and waits up to
5 seconds more if another routectl process keeps the credentials file locked, and up to 1 second for a last
try to save a renewed login. A normal stop takes a moment;
the `TimeoutStopSec` of the systemd recipe covers these limits. The two service recipes are in
[Run routectl in the background](RUN-IN-BACKGROUND.md).

## 3. What the first start after an update does

**It may upgrade the usage database.** Stop every other routectl that uses the same database before you
start the new version. A new version can change the format of the usage database. Before
routectl changes the file, it copies the database to a file beside it, named
`usage.db.pre-v<N>-<UTC time>.bak`, where `<N>` is the format number the database had. Then it upgrades the
file and keeps your history. The log has these two lines, the second one after the last format step,
with the number of steps in `steps`:

```
copied usage db aside before upgrading it path=/home/user/.config/routectl/usage.db.pre-v<N>-<UTC time>.bak from_version=<N> to_version=<n>
applied usage schema migrations from_version=<N> to_version=<n> steps=<k>
```

If a format step fails after earlier steps of the same upgrade finished, the log has
`usage schema migration stopped before the current format`, with the format number reached in
`reached_version`. The next start continues from that format.

- The copy holds the usage database only, not your config, logins or keys. It is as large as the database.
- After an upgrade has finished, routectl keeps the copy it just made and the newest one before it, and
  removes older ones. A failed attempt removes no copy.
- routectl answers no request until the upgrade has ended. On a large database that can take more than a
  minute.
- Stopping routectl during the upgrade is safe: that ends the upgrade at once, loses no history and no
  finished copy, and the next start tries again.
- The upgrade needs free space of 1.5 times the size of the database, plus 17 MB, beside it.
- A new database, and one that is already in the current format, gets no copy.
- When another process still has the database open after 60 seconds, or there is no room, routectl does not
  upgrade the database. It keeps answering requests and records no usage. The log has one ERROR line that
  names the cause: stop the other routectl, or free the space, then restart.

A version from before the update cannot read the upgraded file. To go back to it, put the copy in the
place of the database; see the last entry under [What commonly goes wrong](#what-commonly-goes-wrong).

**It may refuse your config.** A release can retire a config key. routectl then refuses to start and names
the key; see [What commonly goes wrong](#what-commonly-goes-wrong).

## 4. Uninstall

1. **Stop routectl, and remove its service if you made one.**

   In a terminal, press Ctrl+C.

   For a systemd user unit:

   ```bash
   systemctl --user disable --now routectl
   rm ~/.config/systemd/user/routectl.service
   systemctl --user daemon-reload
   ```

   If you raised the log level with `systemctl --user edit routectl`, also remove the folder
   `~/.config/systemd/user/routectl.service.d`. If you turned on lingering only for routectl, turn it off
   with `loginctl disable-linger`.

   For a Homebrew service:

   ```bash
   brew services stop routectl
   ```

   Homebrew's manual says of this command: "Stop the service formula immediately and unregister it from
   launching at login (or boot), unless --keep is specified."
   ([brew manual](https://docs.brew.sh/Manpage), read 2026-12-08.)

2. **Remove the binary.**

   | Installed with | Remove it |
   |---|---|
   | The install script | `rm ~/.local/bin/routectl` |
   | Homebrew | `brew uninstall routectl`, then `brew untap meepolabs/tap` if you use nothing else from that tap |
   | cargo binstall | `cargo uninstall routectl-cli`. If cargo does not know the package, delete `~/.cargo/bin/routectl`. |
   | A Windows download | Delete the `.exe`. |
   | A source build | Delete your clone. |

   The install script wrote nothing but the binary. It never edits a shell startup file; if you added its
   folder to your `PATH` yourself, remove that line.

3. **Remove the config folder.** Everything routectl writes is in one folder: `~/.config/routectl/`, or
   `$XDG_CONFIG_HOME/routectl/` when that variable is set to a full path. On Windows it is
   `%USERPROFILE%\.config\routectl`. A file you placed elsewhere yourself, with `--config` or with `db_path`
   under `[usage]`, is where you put it.

   ```bash
   rm -r ~/.config/routectl
   ```

   **This deletes your stored logins and your whole usage history.** It also deletes your config and the
   keys routectl stored for you. Nothing brings them back.

   Removing a stored login removes routectl's copy only. routectl sends nothing to the provider, and the
   account itself is not changed.

   To keep the config and the logins and delete only the usage database, stop routectl and run the command
   below. It removes the usage history, what routectl learned about each model, and the copies made before
   an upgrade.

   ```bash
   rm ~/.config/routectl/usage.db*
   ```

4. **Undo what you set up elsewhere.** routectl does not write these, so it cannot remove them:

   - The address and the placeholder key you gave each harness: `ANTHROPIC_BASE_URL` and
     `ANTHROPIC_API_KEY` in your shell or in `~/.claude/settings.json`, and the `routectl` provider in
     `~/.codex/config.toml`. A harness that still points at `127.0.0.1:8787` cannot connect. They are listed
     in [Connect a harness](CONNECT-A-HARNESS.md).
   - API keys you exported in a shell startup file for routectl to read.
   - A timer or cron entry that runs `routectl prices refresh`, if you made one.

### What is in the config folder

| File or folder | What it holds |
|---|---|
| `config.toml` | Your config. |
| `credentials.json` | The stored logins of your subscription accounts. |
| `secrets/` | API keys that `routectl provider add` or `routectl init` stored for you, one file for each key. |
| `usage.db`, `usage.db-wal`, `usage.db-shm` | The usage history, what routectl learned about each model from live traffic, and earlier readings of the usage limits of subscription accounts. |
| `usage.db.pre-v<N>-<UTC time>.bak` | Copies of the usage database that routectl made before it upgraded the format. Two after an upgrade; failed attempts can leave more. |
| `prices.json` | The price table that `routectl prices refresh` downloaded. |
| `conversation_key_salt` | A random secret, made once for each install. routectl uses it to give a conversation a key when the harness sends no conversation id. It holds no login. Deleting it starts new keys from the next start. |
| `installation_id` | A random id that routectl sends with the requests of a ChatGPT subscription account. Present only with such an account. |
| `cookies/chatgpt.json` | Cookies from the ChatGPT address that routectl keeps between starts. They hold no login. Written for a ChatGPT subscription account; another provider in the OpenAI Responses format can create it too. |
| `config.toml.lock`, `credentials.json.lock` | Empty files. routectl uses them as locks while it writes the file beside them. |
| `listener-token` | Your listener token, if you created one as [Connect a harness](CONNECT-A-HARNESS.md#what-every-harness-needs) describes. routectl does not write it. |
| `mitm-certs/` | Certificates for Remote Control, which is under development, not ready to use. Present only when the config has a `[mitm]` table. |
| `catalog_overlay.json`, `catalog_overlay.json.lock`, `catalog_state.json`, `catalog_import_state.json` | Left by earlier versions. routectl no longer reads them. |

routectl writes no log file of its own. Its log goes to the terminal, or to the service manager that runs
it.

## Check that it worked

After an update, both of these show the new version:

```bash
routectl --version
curl http://127.0.0.1:8787/health
```

After an uninstall, `command -v routectl` prints nothing, and `curl http://127.0.0.1:8787/health` cannot
connect.

## What commonly goes wrong

**`routectl --version` still prints the old version.** `command -v routectl` shows the file your shell
runs. If it is not the one you updated, you have two installs. Remove one.

**`/health` still shows the old version.** The running copy was not restarted. Do step 2.

**`routectl usage` says the database predates this binary.**

```
usage db at /home/user/.config/routectl/usage.db predates this binary (schema <n>, need <n>); start the service once to migrate it
```

The command is the new version and the running copy is still the old one. Restart it; the first start
upgrades the database.

**routectl refuses the config after an update.** A key that a release retired is named, with what replaces
it. For example:

```
error: `log` is retired: set ROUTECTL_TRACE_HEADERS / ROUTECTL_TRACE_BODY_BYTES / ROUTECTL_LOG_REDACT_PROMPTS in the environment; delete it
```

Change the config by hand as the message says. A config written for 0.9 or earlier is refused as a whole,
with a message that starts with `error: config version missing`. The
[support policy](SUPPORT.md#what-is-promised-before-10) says what to do with it.

**routectl says the config is in the old folder.** Versions up to 0.9 kept their files in
`~/Library/Application Support/routectl` on macOS and in `%APPDATA%\routectl` on Windows. The message starts
with:

```
error: the config is in the old folder: found "/home/user/Library/Application Support/routectl/config.toml", but routectl now reads "/home/user/.config/routectl/config.toml", which does not exist. routectl moved nothing.
```

Move the files yourself. On macOS:

```bash
mkdir -p ~/.config/routectl
mv ~/Library/Application\ Support/routectl/* ~/.config/routectl/
```

On Windows, move them from `%APPDATA%\routectl` to `%USERPROFILE%\.config\routectl`.

**After going back to an older version, usage is no longer recorded.** The older version cannot read the
upgraded database. `routectl usage` prints an error that starts with:

```
error: usage db schema version <n> is newer than supported <n>
```

`routectl serve` still answers requests. It logs an error that contains
`usage db open failed -- running degraded (records will be dropped)` and records nothing. Put back the copy
that routectl made before the upgrade:

1. Stop routectl. If the older version is 0.9 or earlier, also put back the config file you used with it:
   those versions refuse a config written for this one and do not start.
2. In the config folder, find the copies named `usage.db.pre-v<N>-<UTC time>.bak` whose `<N>` is no higher
   than the second number in the error. Take the one with the highest `<N>`; of two with that `<N>`, the one
   with the later time.
3. Replace `usage.db` with that copy, and delete `usage.db-wal` and `usage.db-shm` if they exist.
4. Start the older version again.

Usage recorded since the upgrade, and what routectl learned about each model since then, are not in the
copy, so going back loses them. A version that makes these copies prints the same steps in the error itself. "Restoring the usage database" in the
[configuration reference](CONFIGURATION.md#restoring-the-usage-database) has the details, among them what
to do when no copy fits: leave the three files as they are and run a version that can read them.

## Next

The [support policy](SUPPORT.md) says what can change between releases and what is promised to stay.
