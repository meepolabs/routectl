# Pool several accounts

This page puts two or more subscription accounts of the same provider into one pool, so routectl spreads
conversations across them and moves on when one account is unavailable. It starts from one working account;
if you have none yet, do [Set up a subscription account](SETUP-SUBSCRIPTION.md) first.

Pooling accounts is the use that provider terms are most likely to restrict. Read
[Responsible use](../README.md#responsible-use) and the provider's own terms before you add a second
account.

![A request arrives at a pool of three accounts. The first account is unavailable, so the request goes to
another account in the pool.](assets/account-pool.svg)

The examples add a second Claude account. For ChatGPT accounts, use `codex` wherever the examples say
`anthropic`.

## Before you start

- `routectl whoami` lists one account:

  ```
  seat: anthropic (default)
  ```

  routectl calls a stored account a seat, here and in the config.

- `routectl config check` names a pool that accepts new logins and ends with `ok.`:

  ```
  pool `anthropic` has 1 member (anthropic-default=default); seat_selection sticky-least-loaded (default); accepts new logins: yes
  ```

- A model routes to the pool, not to the single account. In `~/.config/routectl/config.toml`, the model's
  `provider` is the pool name `anthropic`, not `anthropic-default`.

## 1. Sign in to the second account with a label

Every account after the first needs a label, a short name of your choosing. The examples use `work`.

```bash
routectl login anthropic --label work
```

Before you approve in the browser, make sure it is signed in to the second account at the provider's site.
Step 3 shows how to check which account was stored.

```
Logged in to Anthropic (claude.ai) as <second-email> (provider id: anthropic). Token expires in <n> seconds.
```

## 2. Accept the config change

routectl shows the entry for the new account and the pool's new member list:

```
Credential stored. This config change would route to it:

[providers.anthropic-work]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic#work"
auth       = "bearer"

[pools.anthropic]
members = ["anthropic-default", "anthropic-work"]
```

Answer `y` at `apply anyway? [y/N]`:

```
config updated: [providers.anthropic-work] now serves this account.
```

The model already routes to the pool, so nothing else changes. A running routectl picks up the new account
by itself.

## 3. Check it

```bash
routectl whoami
```

```
seat: anthropic (default)
  email:       <first-email>
  ...

seat: anthropic#work
  email:       <second-email>
  ...
```

The two `email` lines must differ. If they are the same, the second sign-in was approved as the first
account: sign in to the second account at the provider's site and repeat step 1.

```bash
routectl config check
```

```
oauth seat pools:
  pool `anthropic` has 2 members (anthropic-default=default, anthropic-work=work); seat_selection sticky-least-loaded (default); accepts new logins: yes

ok.
```

To send one short request through the pool without a harness, run `routectl test sonnet`, with the model
name from your config. It prints the name of the provider entry that answered, the answer, and a token
count. It is a real request, so it uses that account's plan like any other request.

To check that every account of the pool has its own login, run:

```bash
routectl provider probe
```

```
PASS anthropic-default: reachable
PASS anthropic-work: reachable
```

Each entry is checked against its own account only. When an account has no stored login, its entry fails
and the next line names the command that logs that account in:

```
PASS anthropic-default: reachable
FAIL anthropic-work: not logged in
       fix: run `routectl login anthropic --label work` to re-authenticate this provider
```

Send requests as before. The Accounts tab of the dashboard at `http://127.0.0.1:8787/` shows each account
and its usage.

## How routectl picks an account

- A conversation stays on one account. Its first request picks an account, and every later request of that
  conversation goes back to the same one. This keeps the provider's prompt cache for that conversation
  usable.
- New conversations are spread across the accounts.
- When a conversation's account is unavailable, the request goes to another account in the pool.
- routectl tells conversations apart by the session id the harness sends. Claude Code sends one. When a
  harness sends none, routectl derives one from the conversation's opening (its system prompt and first
  user message), so that conversation is kept on one account too. Two conversations that open identically count
  as one.

The full rules are under "Credential pools" in the [configuration reference](CONFIGURATION.md).

## A whole config, for reference

This is a complete config for two Claude accounts in one pool. It loads as it stands; requests succeed once
both logins are stored.

```toml
version = 5

[providers.anthropic-default]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic"
auth       = "bearer"

[providers.anthropic-work]
format     = "anthropic-messages"
base_url   = "https://api.anthropic.com"
credential = "oauth://anthropic#work"
auth       = "bearer"

[pools.anthropic]
members            = ["anthropic-default", "anthropic-work"]
accepts_new_logins = true

[models.sonnet]
provider = "anthropic"
upstream = "claude-sonnet-4-6"

[aliases]
default = "sonnet"
```

- Each account is its own `[providers.X]` entry. The part after `#` in `credential` is the label.
- `members` lists the entries in the pool.
- `accepts_new_logins = true` lets a later `routectl login anthropic --label <label>` add its account to
  the pool. Without it, routectl adds the entry but leaves the member list alone.
- The model's `provider` is the pool name.
- `upstream` is the provider's own id for the model.
  [Set up a subscription account](SETUP-SUBSCRIPTION.md#3-add-a-model) says where to find the ids.

## Remove an account

```bash
routectl logout anthropic --label work
```

```
Logged out of anthropic#work. Credentials removed from <path>/credentials.json.
```

The account stays in the pool as unavailable, and requests go to the others. To remove it for good, also
delete its `[providers.anthropic-work]` entry and its name from `members`.

## What commonly goes wrong

**Requests still go to one account only.** Check that the model's `provider` is the pool name. A model that
names `anthropic-default` uses that one account and never the pool.

**`routectl whoami` shows the same email twice.** The second sign-in was approved as the first account. Sign
in to the second account at the provider's site, then run `routectl login anthropic --label work` again.

**The sign-in adds the entry but not the pool member**, with this note:

```
[pools.anthropic] does not accept new logins, so its membership was left alone; add `accepts_new_logins = true` to let future logins grow it
```

Add `accepts_new_logins = true` to the pool and the entry's name to `members`.

**`routectl doctor` warns about a member:**

```
WARN anthropic: pool `anthropic` has 2 members (anthropic-default=default, anthropic-work=work); seat_selection sticky-least-loaded (default); accepts new logins: yes; no stored credential for anthropic-work
```

That account is not signed in. The pool keeps working with the others. Run
`routectl login anthropic --label work`, or remove the member.

**A request fails with status 503 and this message:**

```
no eligible target for this request (reason: credential_unusable); run `routectl doctor` to see why
```

No account in the pool has a usable login. Run `routectl doctor` and sign in to at least one.

**`` `pools.anthropic.seat_selection` is retired: use sticky-least-loaded; delete it ``** The config sets
`seat_selection = "round-robin"`, which no longer exists. Delete the line.

**The request fails with an error from the provider.** See [Troubleshooting](TROUBLESHOOTING.md).
