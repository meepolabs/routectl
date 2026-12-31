# Set up fallback

This page puts a second model behind a model name, so that a request is answered by the second model when
the first one fails. Use it when you have two models that can stand in for each other, for example the same
model at two providers. It starts from a config in which both models already answer.

## Before you start

- `routectl config check` ends with `ok.`
- Your config has two model entries. A model entry is one `[models.X]` table in
  `~/.config/routectl/config.toml`; `X` is the name you gave it. The examples use `sonnet`, a model on a
  Claude subscription account from [Set up a subscription account](SETUP-SUBSCRIPTION.md), and
  `sonnet-bedrock`, the model from [Set up a Bedrock provider](SETUP-BEDROCK.md).
- Each of the two answers when you ask for it by its own name. This command sends one short request to the
  provider and prints the answer:

  ```bash
  routectl test sonnet-bedrock
  ```

  ```
  [provider: bedrock, model: sonnet-bedrock]
  <the answer>

  [tokens: prompt <n> + completion <n> = total <n>]
  ```

  Run it for `sonnet` too. A second model that does not answer by itself does not answer as a fallback
  either.

## 1. Make the alias a list

An alias is one line in the `[aliases]` table. Its key is a model name that a harness asks for, and its
value is the model entry that answers. When the value is a list, routectl tries the entries in order and
moves to the next one when an entry fails. The docs call such a list a fallback chain.

Open `~/.config/routectl/config.toml` and change the `default` line of the `[aliases]` table into a list:

```toml
[aliases]
default = ["sonnet", "sonnet-bedrock"]
```

Keep the other lines of your `[aliases]` table as they are.

- Write the list in the file. `routectl config set` stores one name, not a list.
- A chain can have more than two entries.
- Any alias can be a chain, not only `default`. For which alias answers which model name, see
  [Use your harness with a different model](USE-ANOTHER-MODEL.md).

## 2. Check it

```bash
routectl config check
```

The output ends with `ok.` A running routectl reads the file again when it changes, so the chain applies
to the next request without a restart.

To see the chain as routectl reads it, open the dashboard at `http://127.0.0.1:8787/` and go to the Config
tab. Under "Aliases", the `default` row shows `sonnet then sonnet-bedrock`.

Nothing else changes while the first model answers. The next sections say when routectl moves on, and how
you see that it did.

## A whole config, for reference

This is a complete config with one Claude subscription account, one Bedrock provider and a chain over both.
It loads as it stands; requests succeed once the login is stored and the AWS credentials on the machine can
call the model. It belongs in `~/.config/routectl/config.toml`.

```toml
version = 5

[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"

[pools.anthropic]
members            = ["anthropic-default"]
accepts_new_logins = true

[providers.bedrock]
format     = "bedrock-converse"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"

[models.sonnet]
provider = "anthropic"
upstream = "claude-sonnet-4-6"

[models.sonnet-bedrock]
provider = "bedrock"
upstream = "us.anthropic.claude-sonnet-4-5-20250929-v1:0"

[aliases]
default = ["sonnet", "sonnet-bedrock"]
```

## What makes routectl move to the next entry

routectl moves on when an entry fails in one of these ways. No setting turns this off for one kind of
failure.

| What happens at the entry | What routectl does |
|---|---|
| The provider answers with a rate limit (status 429), a server error or an overload (500, 502, 503, 529). | Tries the same entry again a limited number of times (see below), then moves on. |
| No answer comes back: the connection fails, or the attempt runs out of time. | The same. |
| The provider's reply arrives, but routectl cannot read it. | Moves on, without asking the same entry again. |
| The provider refuses the credential (401, 403). | Moves on. After a 401 it first tries the entry once more. |
| A subscription account's login cannot be renewed right now (the login service is down or does not answer). | Moves on. The account stays in use for later requests. |
| The provider refuses the request (400, 404, 408, 409, 413, 422). | Moves on. After a 400 or 422 it also skips every later entry at the same provider address, with the exceptions in the note below. |
| A streamed reply fails before its first content, or ends without any in the ordinary way or with a full context window. | Moves on. |
| The entry is a subscription account with no usable login. | Skips the entry without calling the provider. |
| The entry is being rested after repeated failures (see "Resting" below). | Skips the entry without calling the provider. |

- **The harness sees one reply.** It gets the answer of the first entry that answers. The `model` field of
  the reply repeats the name the harness asked for, whichever entry answered.
- **A reply in which the model refuses is a reply, not a failure.** The same holds for one a filter blocked and for
  one that reached its output token limit, even before any content: the harness gets it, and routectl does not move on.
- **When every entry fails**, the harness gets the error that says the most about the request, not
  simply the last one. A context window exceeded ranks highest, then a refused request (400 or a content
  policy refusal), then every other error (an unsupported feature, a rejected credential, a rate limit, an
  outage, a timeout). One refused request ranks below all of these: Codex's answer that a model is not
  supported for the ChatGPT account that asked. Between errors of the same rank, the later one wins, so a
  chain that only hit outages returns the last entry's error. A local refusal (an entry that was skipped
  without being called) is returned only when no entry answered; the log names it. The log keeps a line
  for every entry tried; see the
  [configuration reference](CONFIGURATION.md#same-target-retry-counts-retryclasses).
- **Put the second entry at a different provider.** A provider that answers 400 or 422 has judged the
  request itself, so routectl skips the later entries at that provider address for this request. Three
  refusals it recognizes reach differently. A request too long for the model skips every later entry
  that sends the same upstream model id, at any provider and on any account, except an entry whose
  `[models]` entry declares a strictly larger `context_window` than the one that failed. A request that
  needs a feature the model lacks skips only that `[models]` entry; another entry sending the same
  model id is still tried. Codex's answer that a model is not supported for the ChatGPT account that asked
  skips only that entry; another account at the same address is still tried. Which refusals it recognizes
  is under "Same-target retry counts" in the
  [configuration reference](CONFIGURATION.md#same-target-retry-counts-retryclasses).
- **Running out of time is slow by default.** An attempt may take 30 minutes, and a streamed reply 5
  minutes until its first content, before routectl gives up on it. Both limits can be set per provider;
  see "Per-provider runtime gates" in the
  [configuration reference](CONFIGURATION.md#per-provider-runtime-gates).
- **Resting.** After 5 failed attempts in a row, routectl stops calling a model entry for 60 seconds and
  sends requests straight to the next entry. When the model entry is on a pool, it rests only the account
  that failed. Only the failures of the first two rows of the table count;
  a refused credential or a refused request does not. A rate limit or an overload that comes with a `retry-after` time
  of more than 5 seconds rests the entry at once, for that time and at most one hour. These are the defaults
  from "Per-provider runtime gates" and "Honoring upstream resets" in the
  [configuration reference](CONFIGURATION.md#per-provider-runtime-gates).

## What does not

- **A streamed reply that fails after content has started.** The harness has already received part of the
  answer. It gets an error inside the stream, and routectl does not start the request again at another
  entry.
- **A request that carries the header `x-routectl-disable-fallbacks: 1`.** It ends with the error of the
  first entry. Send the header to test the first entry of a chain by itself.
- **A token count request** (`/v1/messages/count_tokens`). It returns the error of the first entry, unless
  that entry cannot count tokens (an answer with status 501 included), its managed login cannot be used right
  now, the attempt ran out of time or routectl could not read the reply.
- **An availability check.** By default routectl treats a request whose `max_tokens` is 1 as a check, not
  as work. When a check fails at the provider, it returns that error and is not moved to another model
  entry.
- **A status routectl cannot classify.** In a test run, a provider that answered with status 600 ended the
  request, and the harness received that status.

## Retries on the same entry

Before it moves on, routectl tries the same entry again when the failure can pass by itself: a rate limit,
a server error, an overload, a timeout or a connection failure. By default that is at most two more tries
for the whole request, and none for a streamed request; "Same-target retry counts" in the
[configuration reference](CONFIGURATION.md#same-target-retry-counts-retryclasses) has the settings.

## See that a fallback happened

The reply does not show it. Look in one of these three places. The outputs are from a test run in which
local stand-ins took the place of both providers, and the first one answered every request with status
529.

**The log** is in the terminal where `routectl serve` runs. A `WARN` line that contains `fallback to next`
names the entry that failed. The line that ends the request, `request finished`, names the entry that
answered and counts the entries routectl moved past:

```
WARN ... fallback to next ... model=sonnet ...
INFO ... request finished ... outcome=ok http_status=200 ... alias="default" model="sonnet-bedrock" upstream="us.anthropic.claude-sonnet-4-5-20250929-v1:0" provider="bedrock" ... fallback_count=1 ...
```

`fallback_count=0` means the request stayed at the first entry. Each account of a pool counts as an entry
here and in the dashboard figure below, so a request that moved to the next account of a pool is counted
too.

A rate limit (status 429) that a later entry or account made up for is not a `WARN`. It is one `INFO` line
for each entry that was limited, written when the request is answered:

```
INFO ... fallback to next ... model=sonnet ... status=429 refused_attempts=1
```

When no later entry answers, each refused attempt is a `WARN` line that contains `upstream error` and
`status=429` instead.

**`routectl usage`** has no column for fallback. It counts each request under the model entry it ended
at, so requests that fell back are in the row of the second entry:

```bash
routectl usage --today
```

```
== today ==
model           reqs  err  input  output  cache_read  hit%
sonnet-bedrock     1    0      9       7           -     -
total              1    0      9       7           -     -
```

**The dashboard** is at `http://127.0.0.1:8787/`.

- The Now tab has a figure named "Served by fallback": the share of requests answered by a later entry
  of their chain. In the test run it read `100%`, with `1 of 1 req` under it.
- On the Traffic tab, under "Group by", choose "Alias" and open the `default` row with the button at its
  left. Under "Alias chain" there is one line per entry, with the requests it answered. In the test run,
  "Step 1" was `sonnet` with `0 req`, and "Step 2" was `sonnet-bedrock` with `1 req`.
- While an entry is being rested, the Now tab lists it under "Needs attention" with the words
  `Circuit open`. `routectl doctor` prints the same under `[Needs attention]`:

  ```
  verdict: degraded: sonnet: Circuit open, for under 1 min
  ```

  For a model entry on a pool, the name is followed by `#` and the account's provider entry, such as
  `sonnet#anthropic-default`.

## What commonly goes wrong

**`routectl config set` rejects the list.** The message contains:

```
alias `default`: target `["sonnet", "sonnet-bedrock"]` is not a known model nickname in [models] and is not an alias key
```

`config set` stores its value as one name. routectl calls the name of a model entry a nickname. Write the
list in the file, as in step 1.

**`routectl config check` reports `cycle detected`.**

```
alias `sonnet`: cycle detected: sonnet -> sonnet
```

The alias has the same name as an entry of its own list. Give the alias a name that is not in the list, or
use `default`.

**`routectl config check` reports `is not a known model nickname in [models] and is not an alias key`.** An
entry of the list is not the name of a model entry. Correct the spelling, or add the model entry.

**`routectl config check` reports `chain is empty`.** The list has no entries. Put at least one model
entry in it.

**Every request is answered by the second entry.** The first entry fails each time, and the chain hides
it. Read the `WARN` lines above `fallback to next` in the log for the provider's status. An `INFO` line
`fallback to next` with `status=429` means the first entry is being rate-limited. Then ask for the first
entry by its own name with `routectl test sonnet` to see the error.

**`routectl test default` prints an answer under `note: target ... skips model(s) that failed to build`.**
routectl could not set up the entries the note lists, for example because a key variable is not set.
Another entry answered. The reason stands beside each name; correct it, because `routectl serve` refuses to
start while an alias lists such an entry.

**The log says `chain exhausted; no fallback target available; request will fail`.** The last entry failed
too, or the name the harness asked for did not reach the chain. Its `error` field is the last entry's
error; `returned_class` and `returned_status` name the error the harness gets, which an earlier entry may
have returned (see "When every entry fails" above). The `fallback to next` lines above it show every
entry's error; an entry that answered with a rate limit has `upstream error` lines with `status=429`
instead. A harness that asks for `sonnet` gets that
model entry alone. Only a name that resolves to the alias with the list gets the chain; see
[Use your harness with a different model](USE-ANOTHER-MODEL.md).

**A request fails with status 503 and `no eligible target for this request`.** routectl had no entry left
that it could call, for example because every entry is being rested. See
[Troubleshooting](TROUBLESHOOTING.md).

## Next

[Pool several accounts](SETUP-POOL.md) covers the other way to keep requests answered: several accounts of
the same provider behind one model entry.
