# Set up a Bedrock provider

This page adds Amazon Bedrock as a provider, gives one of its models a model name, and sends a request to
it. Use it when you have an AWS account with access to models on Bedrock. It starts from a working install
with a config file; if you have neither, start with [Getting started](GETTING-STARTED.md).

## Before you start

- `routectl --version` prints a version.
- `routectl config check` ends with `ok.`
- This machine has AWS credentials that may call Bedrock in the region you plan to use, and the model you
  want is available to your account there. AWS decides both; see
  [Access Amazon Bedrock foundation models](https://docs.aws.amazon.com/bedrock/latest/userguide/model-access.html).

If there is no config file yet, `routectl config check` prints `error: the config file could not be read`.
Create a config that holds only the version line:

```bash
mkdir -p ~/.config/routectl
printf 'version = 5\n' > ~/.config/routectl/config.toml
```

## 1. Add the provider

```bash
routectl provider add --name bedrock --format bedrock-converse \
  --region us-west-2 --secret-ref aws://chain
```

routectl shows the entry it is about to write and asks you to confirm:

```
[providers.bedrock]
format     = "bedrock-converse"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"
this edit changes egress-defining settings: providers.format, providers.cloud, providers.credential, providers.auth
apply anyway? [y/N]
```

After you answer `y`, it prints:

```
added provider `bedrock` (format = "bedrock-converse", auth = "aws-sigv4").
```

- `--region` is required and takes the place of an address. Write the region as AWS does, in lowercase.
- `aws://chain` tells routectl to find AWS credentials the way AWS tools do: environment variables, the
  shared AWS config files, SSO, and container or instance roles. No AWS key goes into the routectl config.
- Add `--yes` to skip the confirmation, for example in a script.

To use a named profile or a Bedrock API key instead, see
[Other ways to give credentials](#other-ways-to-give-credentials).

## 2. Give it a model

Open `~/.config/routectl/config.toml` and add:

```toml
[models.sonnet-bedrock]
provider = "bedrock"
upstream = "us.anthropic.claude-sonnet-4-5-20250929-v1:0"
```

`sonnet-bedrock` is the model name your harness asks for. `upstream` is the model id or inference profile
id exactly as AWS lists it for your account and region.

AWS gives both ids on each model's page, reached from
[Models at a glance](https://docs.aws.amazon.com/bedrock/latest/userguide/model-cards.html) (read
2026-12-08). AWS changes its model ids over time, so treat the id on this page as an example and check that
page before you copy it. [Tested models](TESTED_MODELS.md) lists the ids the release run covered.

Check the file:

```bash
routectl config check
```

The output ends with `ok.` This check does not contact AWS, so it passes even when the credentials or the
model id are wrong. Step 3 is the real test.

Two more commands check more than the file. Neither needs a running routectl. Each prints a few log lines
with a timestamp before its result.

```bash
routectl provider probe bedrock
```

```
PASS bedrock: reachable
```

For Bedrock, `reachable` means that routectl found the credentials the entry names. `provider probe` sends
no request to Bedrock, so it says nothing about the model id or about your access to the model.

```bash
routectl test sonnet-bedrock
```

`test` sends one short request to the model and prints the name of the provider entry that answered, the
answer, and a token count. It is a real request, billed by AWS like any other. It tests the credentials,
the region and the model id together.

## 3. Send a request

Start routectl, or leave it running if it already is:

```bash
routectl serve
```

From another terminal, ask for the model by name:

```bash
curl http://127.0.0.1:8787/v1/messages \
  -H 'content-type: application/json' \
  -H 'anthropic-version: 2023-06-01' \
  -d '{"model":"sonnet-bedrock","max_tokens":64,"messages":[{"role":"user","content":"hello"}]}'
```

The reply is a message in the Anthropic format. An OpenAI-format request to `/v1/chat/completions` with the
same model name works too; routectl translates between the API formats.

To make this model the one that answers any model name routectl does not know, point the `default` alias at
it:

```bash
routectl config set aliases.default sonnet-bedrock
```

```
updated `aliases.default`.
```

## A whole config, for reference

This is a complete config with one Bedrock provider. It loads as it stands; requests succeed once the AWS
credentials on the machine can call the model.

```toml
version = 5

[providers.bedrock]
format     = "bedrock-converse"
cloud      = { name = "aws", region = "us-west-2" }
credential = "aws://chain"
auth       = "aws-sigv4"

[models.sonnet-bedrock]
provider = "bedrock"
upstream = "us.anthropic.claude-sonnet-4-5-20250929-v1:0"

[aliases]
default = "sonnet-bedrock"
```

## Other ways to give credentials

| Flag | What routectl writes | Where the credentials come from |
|---|---|---|
| `--secret-ref aws://chain` | `credential = "aws://chain"`, `auth = "aws-sigv4"` | Wherever AWS tools find them on this machine |
| `--secret-ref aws://profile/<profile-name>` | `credential = "aws://profile/<profile-name>"`, `auth = "aws-sigv4"` | One named profile from the shared AWS config files |
| `--api-key-env VAR` | `credential = "env://VAR"`, `auth = "bearer"` | A Bedrock API key in an environment variable |

To change the credentials of an existing entry, run `provider add` again with the same name and
`--overwrite`:

```bash
routectl provider add --name bedrock --format bedrock-converse \
  --region us-west-2 --secret-ref aws://profile/<profile-name> --overwrite
```

A Bedrock API key can also be stored in a file with `--api-key-stdin`, as described in
[Set up a provider with an API key](SETUP-API-KEY.md#other-places-for-the-key). A short-term key from the
AWS console expires, and routectl cannot renew it.

## Which format to choose

| `--format` | Use it for |
|---|---|
| `bedrock-converse` | Any model on Bedrock. This is the one to start with. |
| `bedrock-invoke` | Anthropic models only. routectl refuses a config that routes another vendor's model to it. |

## Running in the background

A background service does not see the variables of your terminal, so `AWS_PROFILE`, `AWS_ACCESS_KEY_ID` and
the other AWS variables are not set under it. Name the profile in the config with
`aws://profile/<profile-name>`, which reads the shared AWS config files and needs no variable. See
[Run routectl in the background](RUN-IN-BACKGROUND.md).

## What commonly goes wrong

**`routectl serve` exits at once** with a message like this:

```
error: config: 1 model(s) failed to build AND are referenced by routes:
  - sonnet-bedrock: auth: aws credentials unavailable
affected routes:
  alias `default` -> model `sonnet-bedrock`
```

routectl found no AWS credentials. With `aws://chain`, check that the terminal running `routectl serve` has
them. With `aws://profile/<profile-name>`, check that a profile of that name exists.

**`routectl doctor` reports `FAIL bedrock: provider could not be built for probing`.** This is the same
cause: no AWS credentials were found. The `fix:` line under it says to check the credential first.

**`` `--format bedrock-converse` runs on the AWS cloud; pass `--region <REGION>` instead of `--base-url` ``**
`--region` is missing. A Bedrock provider takes a region, not an address.

**`the argument '--region <REGION>' cannot be used with '--base-url <BASE_URL>'`**. Leave out `--base-url`.

**`cloud.region is not a canonical AWS region identifier`**. Write the region in lowercase, as in
`us-west-2`.

**`aws:// credential must be aws://profile/<name> or aws://chain`**. A named profile is written
`aws://profile/<profile-name>`, with the word `profile` in it.

**`is not an Anthropic-family model, but its provider ... is configured with `format = "bedrock-invoke"`**.
The `bedrock-invoke` format works for Anthropic models only. Use `bedrock-converse` for this provider.

**The request fails with an error from the provider.** routectl reached AWS and AWS refused the request,
for example because your account has no access to that model in that region, or the model id is not valid
there. See [Troubleshooting](TROUBLESHOOTING.md).
