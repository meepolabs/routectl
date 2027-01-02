# Run routectl in the background

This page sets routectl up as a background service, so it starts when you log in and keeps running without
an open terminal. It gives two recipes: `brew services` for a Homebrew install, and a systemd user unit for
Linux. Nothing here is built into routectl; both recipes use the service manager your system already has.

Read it after routectl answers a request when you start it by hand with `routectl serve`. If it does not
yet, start with [Getting started](GETTING-STARTED.md).

## Before you start

- `routectl serve` works in a terminal, and `curl http://127.0.0.1:8787/health` answers while it runs.
- That terminal copy is stopped. Two copies cannot listen on the same port.

## 1. Move keys out of the environment

A background service does not see the variables of your terminal. A key that routectl reads from an
environment variable is therefore missing under a service, and routectl refuses to start:

```
error: config: 1 model(s) failed to build AND are referenced by routes:
  - anthropic-api: auth: env var ANTHROPIC_API_KEY not set
affected routes:
  alias `default` -> model `anthropic-api`
```

List the keys your config reads from the environment:

```bash
grep 'env://' ~/.config/routectl/config.toml
```

No output means there is nothing to move. For each line it prints, store the key in a file instead. Run
`provider add` again with the same name, format and address the entry has now, and pipe the key in:

```bash
printf '%s\n' "$ANTHROPIC_API_KEY" | routectl provider add --name anthropic-api \
  --format anthropic-messages --api-key-stdin --overwrite --yes
```

```
added provider `anthropic-api` (format = "anthropic-messages", auth = "x-api-key").
```

`--overwrite` replaces the existing entry. routectl writes the key to a file under
`~/.config/routectl/secrets/` that only you can read, and the config now points at that file. The command
is explained in [Set up a provider with an API key](SETUP-API-KEY.md#other-places-for-the-key).

What does not need moving:

- A subscription account you signed in to with `routectl login`. The login is already stored in a file.
- A key that is already a `file://` reference.

AWS credentials held in environment variables are missing under a service in the same way; see
[Set up Bedrock](SETUP-BEDROCK.md).

Do not put a key into the service definition itself. The systemd manual says of its `Environment=` setting
that it is not suitable for passing secrets.

## 2a. With Homebrew

Use this when you installed routectl with `brew install`, on macOS or Linux.

```bash
brew services start routectl
```

This starts routectl now and again at every login. Check it:

```bash
curl http://127.0.0.1:8787/health
```

| To do this | Run |
|---|---|
| See whether it is running | `brew services info routectl` |
| Restart it, for example after `brew upgrade` | `brew services restart routectl` |
| Stop it and no longer start it at login | `brew services stop routectl` |

**Read the log.** Homebrew writes the service's output to a file. This command prints where, on the line
that starts with `Error log:`:

```bash
brew services info routectl --verbose
```

Follow that file with `tail -f <path>`.

## 2b. With a systemd user unit

Use this on Linux when you installed routectl with the install script or built it yourself.

1. Save this as `~/.config/systemd/user/routectl.service`. Create the folder if it does not exist.

   ```
   [Unit]
   Description=routectl local LLM gateway

   [Service]
   ExecStart=%h/.local/bin/routectl serve
   Restart=on-failure
   RestartSec=5
   TimeoutStopSec=60

   [Install]
   WantedBy=default.target
   ```

   `%h` stands for your home folder, and `~/.local/bin` is where the install script puts the binary. If
   yours is elsewhere, `command -v routectl` prints the path to use.

   `TimeoutStopSec` leaves routectl time to stop by itself: up to 20 seconds for the requests in progress
   and for a login that is just being renewed, also when nobody uses routectl,
   2 for a reload that is still running, 12 for saving what routectl has learned about models, 5 for the
   usage records, 5 for a locked credentials file and 1 for a last try to save a renewed login, 45
   together. The rest is a margin. With less, a slow stop can be cut off before the usage records are
   written.

2. Load the unit, then start it now and at every login:

   ```bash
   systemctl --user daemon-reload
   systemctl --user enable --now routectl
   ```

3. Check it:

   ```bash
   systemctl --user status routectl
   curl http://127.0.0.1:8787/health
   ```

| To do this | Run |
|---|---|
| Restart it, for example after installing a new version | `systemctl --user restart routectl` |
| Stop it and no longer start it at login | `systemctl --user disable --now routectl` |

**Read the log.** systemd keeps the service's output in the journal:

```bash
journalctl --user -u routectl -f
```

Leave out `-f` to page through earlier lines.

**Keep it running after you log out.** A user unit starts at your first login and stops when your last
session ends. On a machine you reach over SSH, or one that should serve requests with nobody logged in,
turn on lingering for your user once:

```bash
loginctl enable-linger
```

A routectl that runs all the time answers any program on the machine at any time, and a web page open in your
browser can reach it too. Set a listener token, kept in a file as shown under
[What every harness needs](CONNECT-A-HARNESS.md#what-every-harness-needs), and restart the service: tokens are
read only at start.

**Raise the log level.** Run `systemctl --user edit routectl`, add these two lines, save, and restart the
service:

```
[Service]
Environment=ROUTECTL_LOG=debug,aws_config=warn
```

At this level routectl also logs more of the error text a provider returns, and those lines stay in the
journal after you remove the setting. Remove the two lines as soon as you have what you need. What the
levels show is in [Logging](LOGGING.md).

## Changing the config while it runs

A running routectl picks up edits to its config file by itself, service or not. Most changes,
including new providers, models and aliases, apply to the next request, with no restart.

A few settings are read only at start, the port and the listener tokens among them. `routectl config set`
says so when you change one:

```
updated `server.port`; restart required for: server.port
```

Restart the service then, and after you install a new version of routectl.

## What commonly goes wrong

**The service keeps restarting and never answers.** routectl exits when it cannot start, and the service
manager starts it again a few seconds later. The reason is in the log. The two usual ones:

- `env var ... not set`. A key is still read from the environment. Do step 1.
- `Address already in use`. Another routectl still runs, often in a terminal. Stop that one.

**It works in a terminal but not as a service.** The difference is the environment. Besides keys, this
affects `XDG_CONFIG_HOME` and `ROUTECTL_CONFIG`: if you set either in your shell, the service does not see
it and looks for the config in `~/.config/routectl/`.

**`systemctl --user status routectl` shows `status=203/EXEC`.** systemd could not run the file named on the
`ExecStart` line. Correct the path, then run `systemctl --user daemon-reload` and
`systemctl --user restart routectl`.

**A request fails although the service runs.** See [Troubleshooting](TROUBLESHOOTING.md).
