# Support policy

This page says what routectl promises and what it does not: which harnesses (the client programs, such as
Claude Code or Codex) are tested, what can change between releases, which platforms get a binary, and where
to report a problem. Read it before you depend on routectl for something that must keep working across
upgrades.

routectl is maintained by Meepo Labs. The page is short on purpose: a promise that is not written here is
not made.

## What TESTED and SHOULD WORK mean

The pages about harnesses use two labels.

- **TESTED** means the harness ran in routectl's release run at a named version. The release run is a set
  of real sessions, driven through routectl against real providers (the services routectl sends requests
  to), before the release. Parts of it are run again when routectl changes after it.
  [Tested models](TESTED_MODELS.md) names the harness versions and the models of each run.
- **SHOULD WORK** means the client speaks one of the three API formats routectl accepts (Anthropic
  Messages, OpenAI Chat Completions, OpenAI Responses) but is not part of the release run. It is expected to
  work. Report it if it does not.

[Connect a harness](CONNECT-A-HARNESS.md) gives the label for each harness.

A TESTED label covers the version that was run. Harness vendors release often; see
[Client versions](#client-versions).

## Platforms

The release workflow builds four binaries today: Linux x86_64, Linux aarch64, macOS on Apple silicon, and
Windows x86_64.

- The release run is on Linux x86_64.
- The other three binaries are built by the release workflow, which starts each one once to check that it
  prints its version. They are not part of the release run.
- Windows has no installer. Download the `.exe` from the release page.
- The Linux binaries need glibc 2.35 or later. There is no binary for systems built on musl, such as
  Alpine.

The [README](../README.md#install) has the install commands.

## What is promised before 1.0

One thing.

**A config key that stops working is named.** When a release removes or renames a config key, routectl
refuses a config that still uses it, and the error names the key. The release notes name the same key.
You change the config by hand, as the message says; there is no command that converts a config.
"Retired config keys" in the [configuration reference](CONFIGURATION.md#retired-config-keys) lists the
retired keys and the message for each.

This starts with configs written for 0.10. A config written for 0.9 or earlier has no `version` line.
routectl refuses that file as a whole and names no key. Move it aside, run `routectl init` to write a new
one, and carry your settings over by hand.

## What is not promised before 1.0

Everything else can change in any release. In particular:

- **The command line.** Commands, flags, the text they print and their exit codes.
- **`--json` output** of any command.
- **The `/status` pages and their JSON.** The dashboard is their reader. A script that reads them can break
  on an upgrade.
- **Log lines.** Their text, their fields and their levels.

The reference pages describe each of these as it is in the release you are reading about. That is a
description, not a promise that the next release matches.

There is no release schedule.

## Client versions

For a Claude or ChatGPT subscription account, routectl presents itself to the provider as that provider's
own client, at a client version built into routectl. The vendors release new client versions often, so a
routectl release falls behind them over time.

- **Claude accounts.** routectl presents a Claude Code version. When your Claude Code is at a different
  version, `routectl serve` logs this warning, at most once for each version it sees:

  ```
  client self-reports a Claude Code version this build does not mint -- the outbound fingerprint is behind the client (never hard-refused)
  ```

  routectl keeps serving requests. The built-in version changes with a newer routectl. To send a newer
  version before that, set `user_agent` on the provider entry, in the form routectl itself sends:
  `claude-cli/<version> (external, cli)`. It replaces the built-in `User-Agent` header of requests through
  that entry, unless a `header_extras` table also sets that header. The warning still appears, and
  routectl's own sign-in and token refresh requests still use the built-in version. See "Operator setup
  checklist" in the [configuration reference](CONFIGURATION.md#operator-setup-checklist).
- **ChatGPT accounts.** routectl presents a Codex version. routectl prints nothing when it is behind; the
  provider may refuse requests. If requests through a ChatGPT account start to fail while Codex itself still
  works with that account, set `codex_version` on the provider entry to the version of your Codex and
  restart routectl. See "`codex_version`" in the
  [configuration reference](CONFIGURATION.md#codex_version-client-identity-override).

For a provider you reach with an API key, routectl adds no client version of its own. The Claude Code
warning can still appear with such a provider, because routectl compares the harness that connects, not the
provider. It changes nothing about those requests.

## Under development

Gemini and xAI (Grok) subscription accounts and Remote Control for Claude Code are under development, not
ready to use. Their settings exist in the config and the commands, and the pages that describe them say the
same. Do not depend on any of them.

## Report a problem

Start with [Troubleshooting](TROUBLESHOOTING.md). If it does not get you unstuck, open a bug report:
<https://github.com/meepolabs/routectl/issues/new?template=bug_report.yml>

The form says what to include. No response time is promised.

A security problem does not go in a public issue. Report it as [SECURITY.md](../SECURITY.md) describes.
