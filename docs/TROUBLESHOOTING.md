# Troubleshooting a failed request

This page is for when a request sent through routectl fails, routectl will not start, or a subscription
account shows no usage reading. It gives a fixed
order to look in, then the messages you are most likely to see, each with what it means and what to do.
Error messages are quoted exactly as routectl prints them, so you can search this page for the text on your
screen.

## Look in this order

1. **Keep the exact error text.** Copy the message your harness or `curl` showed. The first words tell you
   who refused the request:
   - `upstream error (HTTP <status>)` means the provider answered and refused. Status `0` is the exception:
     no HTTP failure status from the provider was recorded (see below).
   - `no eligible target for this request` means routectl refused before calling a provider.
   - `alias ... not configured` means routectl has no route for that model name.
   - `model ... is configured but failed to load` means the model is in your config, but routectl could not
     build its provider.
   - A connection error means routectl was not reached at all.
2. **Run `routectl doctor`.** It checks the config, the credentials and whether each provider can be used.
3. **Open the dashboard** at `http://127.0.0.1:8787/`.
4. **Read the log** in the terminal where `routectl serve` runs.

## Read the doctor report

```bash
routectl doctor
```

Each line of the report starts with `PASS`, `WARN` or `FAIL`. A line that needs action is followed by a
`fix:` line. The last line counts them:

```
summary: PASS 14  WARN 1  FAIL 0
```

- `doctor` exits with an error only when a line says `FAIL`. A `WARN` does not fail it.
- With only API keys configured, this warning is expected and can be ignored:
  `WARN oauth credentials: no oauth providers are logged in`.
- The `[Provider reachability]` section checks each provider, and how depends on the provider. For a service
  you reach at its own address with an API key, it sends one small request with that key, so it needs the
  network. For a subscription account it checks only the stored login. For a provider on AWS it checks only
  that the credential can be found. A `PASS` for those last two does not show that a request would succeed.
- The `[Needs attention]` block at the top shows what is wrong right now, and it needs a running routectl.
  When routectl is not running, the block says so:

  ```
  [Needs attention] unavailable (not_running): the current-conditions list needs the running daemon at http://127.0.0.1:8787/status/attention
  ```

  A `[Model access]` block appears below it when Codex has refused a model for one of your ChatGPT accounts, or
  when that list cannot be read. What either block shows does not change the exit status.

The lines you are most likely to act on:

| Line in the report | What it means | What to do |
|---|---|---|
| `FAIL <name>: provider rejected the probe credential` | The provider answered and refused the key. | Check the key and the variable or file it is read from. |
| `FAIL <name>: provider endpoint unreachable` | Nothing answered at the provider's address. | Check the network and the provider's `base_url`. |
| `FAIL <name>: provider could not be built for probing` | routectl could not read the provider's credential. | See [routectl will not start](#routectl-will-not-start). |
| `WARN <name>: endpoint answered HTTP 429; reachability not confirmed` | The provider rate-limited the check. | Wait and run `doctor` again. |
| `WARN <name>: env:// reference does not resolve` | The variable that holds the key is not set in this terminal. | Export it, then run `doctor` again. |
| `FAIL <name>: not logged in` | A subscription account has no stored login. | Run `routectl login <provider>`. |

## Read the dashboard and the log

The dashboard at `http://127.0.0.1:8787/` has six tabs: Now, Accounts, Traffic, Models, Config and Doctor.
Now shows what needs attention. Traffic shows the requests of the chosen range in groups, by model, alias,
provider or account, with the error rate of each group; it does not list single requests.

routectl writes its log to the terminal, on standard error. A request that routectl could read ends with one
line that contains `request finished`, the outcome and the HTTP status. One that it refused before that, for
example because the body is not valid JSON, has a line with `request refused` and the status instead. When a
provider refused the request, `WARN` lines above `request finished` name the provider and the status it
returned. A rate limit (status 429) that another entry or account made up for is an `INFO` line that contains
`fallback to next`, not a `WARN`. When routectl itself refused the request, the reason is in the reply.

For more detail, raise the log level for one run:

```bash
ROUTECTL_LOG=debug,aws_config=warn routectl serve
```

Keep the `aws_config=warn` part: it holds back one line of the AWS library that names a credential id. At
this level routectl also logs more of the error text a provider returns. When routectl runs as a background
service, its log is not in a terminal; see [Run routectl in the background](RUN-IN-BACKGROUND.md). The log
reference, including what is never logged, is in [Logging](LOGGING.md).

## The provider refused the request

The message starts with `upstream error (HTTP <status>)` and then repeats the provider's own reason. routectl
passes the provider's status on to your harness.

**Wrong or missing key at the provider.**

```
upstream error (HTTP 401): invalid x-api-key
```

The text after the colon is the provider's and differs between providers. The key routectl sent was refused.
Check it with `routectl doctor`; the line to look for is `provider rejected the probe credential`.

**Rate limit.**

```
upstream error (HTTP 429): This request would exceed your organization's rate limit
```

The provider is limiting your account. routectl passes on the provider's `retry-after` value when there is
one, capped at one hour. Wait that long. If this happens often, add a second model to an alias as a
fallback; see "Model routing" in the [configuration reference](CONFIGURATION.md).

**The provider did not accept the request.**

```
upstream error (HTTP 400): max_tokens: Field required
```

The provider answered that something in the request is not valid for that model. The part after the colon
names what. If the same request works when sent to the provider directly, this is worth
[reporting](#report-a-problem).

**No upstream HTTP status.**

```
upstream error (HTTP 0)
```

When the request fails before a response has started, the client receives HTTP 502 with this message;
when the provider sent an error message of its own, it follows a colon. Status 0 is routectl's internal status for a failed attempt with no upstream HTTP failure
status recorded. The failure class tells the causes apart. The common ones are:

- `network-error`: usually the connection failed. The network is down, or the provider's address is wrong.
- `timeout`: routectl's own deadline ran out first (`request_timeout_ms`, or `stream_first_byte_timeout_ms`
  for a stream). The provider may be overloaded, or the deadline too short for the request.
- `refused-reply`: the provider answered, and routectl could not accept the reply. The log says what was wrong
  with it: see [Why a reply was refused](LOGGING.md#why-a-reply-was-refused).

`network-error` does not always mean the connection failed: an OpenAI Responses provider that answers HTTP 200
and then reports the response `failed` or `cancelled` is also recorded at status 0 and classifies `network-error`.

The class is `effective_class` in the logs (`timeout`, `network_error`, ...) and `resolved_class` in the
usage ledger. The `/status/usage` error breakdown (`errors_by_class`) counts inference requests only; a
token-count failure is in the ledger and the logs but not in that breakdown.

## routectl refused the request

**A provider is being rested.**

```
no eligible target for this request (reason: breaker_open); retry after 60s
```

The status is 503, with a `retry-after` value. After repeated failures routectl stops calling a provider for
a short time, so one broken provider does not slow every request. The request before this one shows the real
cause. `routectl doctor` shows the same thing under `[Needs attention]`:

```
verdict: degraded: anthropic-api: Circuit open, for under 1 min
```

Fix the cause, then wait for the time in the message.

**No usable credential.**

```
auth error: server-side credential resolution failed; run `routectl doctor` to see why
```

The status is 503. routectl could not get a working credential for the provider, for example because a
subscription login has expired. The message ends with the words about `routectl doctor` when a stored login is
the cause: run it, then sign in again with `routectl login <provider>` if it says so. Without those words the
cause is another credential, such as an environment variable, a key file or AWS signing. A login that fails
after the reply has started to stream reads `upstream stream error` with the same ending.

```
no eligible target for this request (reason: credential_unusable); run `routectl doctor` to see why
```

The status is 503. routectl already knows that no login for this model can be used, for example because it is not
stored, was refused, or `credentials.json` cannot be read, so it called no provider. `routectl doctor` names the
login and what to do under `[Needs attention]`. Restoring an older `credentials.json` can cost a new sign-in,
because a provider may accept each refresh token only once.

**No route for the model name.**

```
alias `claude-opus-4-8` not configured
```

The status is 404. The harness asked for a model name that is not in your config, and there is no `default`
alias to catch it. Point one at a model you have:

```bash
routectl config set aliases.default <model-name>
```

`curl http://127.0.0.1:8787/v1/models` lists the model names routectl knows.

**The model is configured but failed to load.**

```
model `gpt-5` is configured but failed to load; run `routectl doctor` to see why
```

The status is 404. The model is in your config, but routectl could not build its provider, for example because
its login is not stored or the variable that holds its key is not set. Run `routectl doctor` for the reason. The
dashboard lists the model under "Needs attention" too. With a `default` alias you do not see this message: the
request goes to the default model instead, and "Needs attention" is where the failed model shows.

**A 404 with an empty body.** The harness called an address routectl does not serve, usually `/v1` in the
wrong place. See [Connect a harness](CONNECT-A-HARNESS.md).

**The harness reached routectl through another host name.**

```
this request names a host other than localhost, 127.0.0.1 or [::1], which routectl refuses when no listener token is configured; connect through one of those names or set [server.auth].tokens
```

The status is 403, with error type `permission_error`, and no provider was called. With no listener token,
routectl serves `/v1` only to a request that names `localhost`, `127.0.0.1` or `[::1]`, so a web page cannot
use your accounts by pointing its own site name at your machine. A harness that reaches routectl through a
LAN host name, a container name, an `/etc/hosts` alias or a forwarding proxy names another host and gets this
403. Point the harness at `http://127.0.0.1:8787`, or set a listener token and give it to the harness; with a
token configured, routectl does not check the host. See "Listener auth + routing" in the
[configuration reference](CONFIGURATION.md#listener-auth--routing).

## routectl will not start

**The port is taken.**

```
error: internal: bind 127.0.0.1:8787: Address already in use (os error 98)
```

Another program, often another routectl, already listens on port 8787. The words after the last colon come
from your operating system and differ between systems. Stop the other program, or start routectl on another
port with `routectl serve --port <port>`.

**A key is missing.**

```
error: config: 1 model(s) failed to build AND are referenced by routes:
  - fast: auth: env var DEEPSEEK_API_KEY not set
affected routes:
  alias `default` -> model `fast`
```

A model that an alias routes to cannot get its key. Set the variable in the terminal that runs
`routectl serve`. `routectl config check` only warns about a missing key; `serve` refuses to start.

**The config uses a key that was removed.**

```
error: `log` is retired: set ROUTECTL_TRACE_HEADERS / ROUTECTL_TRACE_BODY_BYTES / ROUTECTL_LOG_REDACT_PROMPTS in the environment; delete it
```

The message names the key and what replaced it. Every key in the retired-key list has a message like this.
Edit the config as it says. The full list is under "Retired config keys" in the
[configuration reference](CONFIGURATION.md).

**The config has no version.**

```
error: config version missing; v5 required. Move the old file aside, run `routectl init` to write a new one, and see https://github.com/meepolabs/routectl/blob/v<version>/docs/CONFIGURATION.md#config-schema-version-version for the current schema. Nothing was written.
```

`<version>` is your routectl version, so the link opens the page for the release you run.

The file was written for an older routectl. Do what the message says: move it aside and run `routectl init`.

**There is no config.**

```
error: config: cannot read config `<path>`: No such file or directory (os error 2)
```

Run `routectl init`; see [Getting started](GETTING-STARTED.md).

## An account shows no usage reading

On the dashboard's Accounts tab, each Claude or ChatGPT account shows bars for how much of each usage window
is used. routectl fills them from two sources: the usage headers on the provider's answers to your requests,
and a background usage poll that asks the provider's usage endpoint about an account that has gone 5 minutes
without a reading (see [Background usage poll](CONFIGURATION.md#background-usage-poll)).

The Accounts tab can show the poll line `usage poll failed (answer not understood)`, or
`usage poll read, no usage windows` with no bars. The provider's usage answer differs between accounts and
plans, so routectl may not understand the one your account gets.

- Your requests are still served. The poll never takes an account out of use.
- After `answer not understood`, the account has no fresh reading, so it ranks below the accounts that have
  one when routectl places a new conversation in a pool. After `read, no usage windows`, routectl treats the
  account as having no usage limit for as long as that reading is fresh, so it can place new conversations
  there first. Neither moves a conversation that is already on an account.
- When the provider's answers to your requests carry its usage headers, the bars fill from them as you use
  the account.

Report it, so routectl can be taught your account's answer. In the bug report, quote the log lines that
contain these texts. Both are in the log at the default level:

```
upstream subscription-quota observation rejected; prior accepted state kept
a usage body member is not a window and was skipped
```

The fields that describe the answer, `body_error`, `body_member`, `body_members`, `member` and `members`,
carry member names and JSON types only, never a value from the answer. The `seat` field names your account as
you configured it, so check it before you paste. The first line is written at most once every 5 minutes for
all accounts together, so it can describe another account. The second is written the first time routectl skips
a member of a given name and shape, at most 32 times in each run of routectl, so look for it from the last
start of routectl, not only at the time of the problem. The log reference is in
[Quota reading INFO lines](LOGGING.md#quota-reading-info-lines) and the
[WARN and ERROR catalog](LOGGING.md#warn-and-error-catalog).

## Report a problem

If this page did not get you unstuck, open a bug report:
<https://github.com/meepolabs/routectl/issues/new?template=bug_report.yml>

The form asks for the routectl version, your harness and its version, your system, the exact error text,
the steps, and the report `routectl doctor` prints. Read the report before you paste it. It leaves out
secret values, but it shows the names you gave your providers, pools and accounts and the model ids you
configured, and it can show a file path. A Bedrock profile ARN used as a model id can contain your AWS
account id. Do not paste your config file or unreviewed logs.

### Report a problem routectl listed itself

The Doctor tab of the dashboard lists, under "Problems since routectl started", the requests that failed
because of routectl itself, the replies it could not read or pass on, and changes to a request or a reply that
it cannot explain. "Known limits" below it holds what a provider's format has no place for, which routectl
therefore leaves out. The lists are kept in memory and start again when routectl does. A provider's outages,
rate limits and refused logins are not in them. While there are such problems, a line near the top of the tab
says how many, and its link goes to the list.

1. Choose **Report** beside a row. A window names the problem at its top and shows the text of the report
   below. Nothing has been sent yet.
2. Read the text. It holds the routectl version, your harness and its version when known, your operating
   system, the kind of problem, the formats, the count and the times, and the model id when routectl's price
   table lists it. For a change it also names the fields that differed. **Include reproduction details** adds
   an outline of a request that showed the problem: its settings, its tools, and the shape and size of its
   messages. The outline holds no text of your messages. The report can contain names of settings or fields
   that your client or provider made up. To leave the outline out, clear the option.
3. Choose **Continue to GitHub**. This opens the bug form in a new tab with those fields filled in. **Opening
   it already sends the text to GitHub**, before you submit anything. The issue is public once you submit it.
4. Fill in the rest, which the window lists under "Still to fill in on GitHub": the setup, what you expected,
   and the `routectl doctor` report, which you read first as described above. Tick the box under "Before you
   submit", then submit the form.

When the outline is too long for a link, the report leaves it out, and the window says so under the option,
with a **Copy** button. Copy it before you continue, then paste it into "Steps to reproduce" on the form.

routectl never sends a report by itself.

### Security problems

A security problem does not go in a public issue. Report it by email as described in
[SECURITY.md](../SECURITY.md).

The [support policy](SUPPORT.md) says what routectl promises, and what it does not.
