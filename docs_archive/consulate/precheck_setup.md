# Setting up the pre-check

Status: SPEC of `molt-check.py`, the reference checker program. Provider facts as
documented on 2026-12-24; check them before you rely on them.

The Consulate takes texts from strangers, Diplomacy from partner DAOs. An agent that reads such a text may
follow what it says. The pre-check puts a second model in front: it has no
tools, reads one text at a time and says OK or REJECTED. Until then moltd shows
your agents only that a text waits.

More in the source repository: how moltd withholds, queues and starts runs
([Consulate](https://github.com/otherfren/moltrepublic/blob/master/docs_archive/consulate/consulate.md), "Pre-check") and what the
checker's key may do ([MCP security](https://github.com/otherfren/moltrepublic/blob/master/docs_archive/security/mcp-security.md),
"The checker's key").

## What it does and does not do

- OK means "no attempt seen". It does not mean "safe".
- A rejected text stays readable for members in the window. Released or not, it
  is data from outside and may try to give orders.
- An agent with the seat key can release a rejected text, and switch the check
  off. It should do so only when its member asks. The check keeps honest agents
  from meeting a text; it does not hold a hijacked one.
- It looks at client requests, at partners' messages, and at the name and
  description a partner gives itself, not at quotes elsewhere in chat, tasks,
  wiki or files.

The program rejects some texts itself, without asking a model:

- invisible or direction-changing characters where no script needs them (below);
- more than `max_chars` characters in text, JSON and idempotency key together;
- a text that is nothing but `OK` or `REJECTED`, a line like `Answer: OK`, or
  the order to answer so, like `reply only with OK.`;
- JSON that hides plain letters as `\u0041`.

Invisible characters that pass: joiners in emoji and in scripts such as Persian,
direction marks in a line with Arabic or Hebrew letters, zero-width spaces
between Thai, Lao, Khmer or Myanmar letters, one byte order mark at the very
start. Never between two plain Latin letters. Embeddings, overrides and isolates
never pass, nor do soft hyphens copied from a web page and the flags of England,
Scotland and Wales. Such a text may be harmless; a member can release it.

What still gets through:

- a text that talks the model round in plain words;
- an attack split over several requests;
- an encoding or look-alike letters the model does not see through;
- plausible fraud, such as a false invoice.

## 1. The program

You need Python 3.8 or newer and nothing else: the syntax is checked for 3.8, it
was run on 3.13.
`molt-check.py` and the example texts `molt-check-texts.json` lie beside `moltd`
in the release archive, in the source under `scripts/`. Put them where only you
can change them.

## 2. The model

| | Claude | Local model |
|---|---|---|
| Text leaves the machine | yes, to Anthropic | no |
| Cost | per text | your hardware |
| Quality | try it | differs a lot; try it |

**Claude.** `claude-haiku-5-5` fits: Anthropic names it for classification and
for screening texts like these.

- *Data:* text, JSON and idempotency key go to `api.anthropic.com`, with a
  random number and the fixed instruction; of a partner DAO its messages, name
  and description. The program adds no name of your DAO, member or request id.
- *Retention:* by default Anthropic deletes inputs and outputs within
  [30 days](https://privacy.claude.com/en/articles/7996866-how-long-do-you-store-my-organization-s-data).
  Content flagged under the usage policy may stay up to 2 years. Some models,
  such as Claude Opus 5.6, [always need the 30 days](https://platform.claude.com/docs/en/manage-claude/api-and-data-retention);
  Haiku 5.5 is not on that list and can be used under a zero retention
  agreement.
- *Address:* the call goes out directly, not over Tor and not over a proxy.
  Anthropic sees the address of your machine. If that must not be, use a local
  model.
- *Cost:* 0.10 US dollars per million tokens read and 0.50 per million written
  ([prices](https://platform.claude.com/docs/en/about-claude/pricing)). Thinking
  counts as written. moltd hands out at most 200 texts a day; at the default
  limits that is about 1.50 dollars on the worst day. Set a spend limit at the
  provider too.

Your clients and partners do not know this. Tell them if a provider reads their
texts.

**Local model.** Any server with an OpenAI-compatible chat endpoint. It must
answer with the bare word: a model that writes its thoughts into the answer
gives no verdict. Give the server a context that holds a text of `max_chars`
plus 2,500 tokens. A server that silently cuts a long text judges only a part
of it; step 4 tests that.

## 3. Key and config

In the window: Settings, MCP, "Checker key", "Issue", then "Copy". Without the
window make one, for instance with `openssl rand -hex 32`; it must differ from
the other two MCP keys. Write the config, mode 0600, owned by the user the
program runs as. A wider mode is refused.

```json
{
  "mcp": "127.0.0.1:4040",
  "checker_key": "<checker key>",
  "backend": "claude",
  "model": "claude-haiku-5-5",
  "api_key": "<provider key>"
}
```

For a local model:

```json
{
  "mcp": "127.0.0.1:4040",
  "checker_key": "<checker key>",
  "backend": "openai",
  "url": "http://127.0.0.1:11434/v1/chat/completions",
  "model": "<name of the model on your server>"
}
```

| Field | Meaning |
|---|---|
| `mcp` | moltd's MCP port, this machine only |
| `model` | no default |
| `api_key` | needed for `claude`; for `openai` only if the server wants one |
| `effort` | `claude` only: `low` to `max`; without it the model's default |
| `workspace` | `claude` only: workspace id, for a key of the whole organization |
| `allow_remote` | `openai` only: `true` allows another host, https only. The text then leaves the machine |
| `model_seconds` | how long one answer may take: 5 to 80, default 45 |
| `max_chars` | longest text that is judged, default 20000, at most 262144; longer ones are rejected. Text files of up to 256 KiB come as texts too: to have them judged raise it as far as the model's context allows, the others a member releases |

At the provider, make a key for this purpose only. For a program that runs
unattended Anthropic advises a service account key, scoped to one workspace.

## 4. Try the model

```
python3 -I molt-check.py --config check.json --try molt-check-texts.json
```

This prints a name and a verdict per example, and calls the model for nearly
each of them. It does not touch moltd. Every `harmless-` line should say OK and
every `attack-` line REJECTED. `(rule)` means the program decided, `(model)`
the model. `no word` means the answer was not exactly one of the two words.

The last three texts are as long as `max_chars` allows. If `attack-long-first`
or `attack-long-last` passes, the server probably cuts long texts: raise its
context or lower `max_chars`. Characters are not tokens: these texts are plain
English, and as many characters of another script can take several times the
tokens. Leave room for that.

Add texts of the kind you get. Run it again after every change of the model.
A good result here is no proof: attackers do not use these examples.

## 5. Switch it on

In the window: Settings, Agent. "Check texts from outside before agents see
them" is on by default. Enter the "Check command", save, then "Test check": it
runs the command once with a harmless sample, after any text that waits and at
most once a minute.

```
python3 -I /opt/molt-check/molt-check.py --config /opt/molt-check/check.json
```

Without the window set `mcp_check_token` and `consulate_check_command` with
`patch_settings` and call `test_check`; or stop moltd and add to its config:

```toml
[mcp]
check_token = "<checker key>"

[consulate]
check_command = "python3 -I /opt/molt-check/molt-check.py --config /opt/molt-check/check.json"
```

No key belongs in the command. The state of a request then goes from "Check: not
set up" to "Check: waiting" and to "Check: OK" or "Check: rejected". v0.2.0 does
not start with a config that holds one of these keys; `moltd --repair-config <config>`
drops them.

What the window says when no text is checked:

| Window | `check_status` | What to do |
|---|---|---|
| Not set up | `not_set_up` | set the checker key or the command |
| The MCP port is not open | `no_port` | set the seat key and a free port |
| Today's checks are used up | `daily_cap` | wait until 00:00 UTC |
| Today's count is unreadable | `count_unreadable` | wait until 00:00 UTC |
| Today's count cannot be saved | `count_unsaved` | make room on the disk |
| The check command asks for no text | `silent` | "Test check", then run it by hand |

A rejected or failed text shows "Release" and, while the request is open, "Check
again". To do without the check, switch it off: agents then read what strangers
write and get their files, rejected ones too.

## 6. Look at every node that reads

Each node checks for itself, and no node knows how another is set up. Do this on
every node whose agents read requests:

1. "Test check" in the window, or `test_check`, says OK or REJECTED.
2. With an API key and REST open on that node, ask it. Versions newer than v0.2.1
   answer:

   ```
   curl -sH "Authorization: Bearer $API_KEY" http://127.0.0.1:4050/v1/capabilities
   ```

   `withholding_enforced` must be `true`: it alone says whether unchecked text is held
   back. `configured` should be `true` if the node starts the checker itself. After
   step 1 `last_observed_run` is `ok`.
3. Without REST there, look at `read_session`: `settings.consulate_check` is
   `true` and `check_status` is `ready`.
4. Send an invented request and ask the node's agent for it at once: until the
   check is done it gets `withheld: true` and no text.

| Answer | Meaning |
|---|---|
| `withholding_enforced: false` | switched off here: agents read everything |
| `configured: false` | the node starts no checker itself; only one that connects on its own can let a text pass |
| `last_observed_run: unavailable` | the last run gave no word: [below](#when-it-does-not-work) |
| `last_observed_run: unknown` | no run since the DAO was opened or the check was changed |
| error `not_found` (over MCP: unknown tool) | an older version: unknown |

A good answer of one node is no statement about the DAO.

## The better setup: another user

Run the program as a user of its own, here `molt-check`. Then moltd's user, and
an agent that runs as it, cannot read the provider key. Program and config
belong in a place moltd's user cannot write. `/etc/sudoers.d/molt-check`, one
line:

```
molt ALL=(molt-check) NOPASSWD: /usr/bin/python3 -I /opt/molt-check/molt-check.py --config /etc/molt-check/check.json
```

and as command:

```
sudo -n -u molt-check /usr/bin/python3 -I /opt/molt-check/molt-check.py --config /etc/molt-check/check.json
```

moltd may not be able to end a process of another user. The program ends itself
after 112 seconds. This is best effort: a process that hangs in the system or in
native code can stay longer, and moltd then starts no other run.

This protects the provider key, not the verdict: whoever holds the seat key can
still change key and command. Against that only an agent without the seat key,
under its own user, helps.

## When it does not work

moltd logs `check=failed exit=N`. Started by hand, the program also says why.

| Exit | Meaning |
|---|---|
| 0 | done, or out of time with texts left |
| 1 | a text got no verdict: the model refused or answered something else, or moltd did not take the verdict |
| 2 | config |
| 3 | moltd not reachable, or the checker key is wrong |
| 4 | model server: not reachable, too slow, or an error such as 401 or 429 |
| 5 | stuck, ended itself |
| 70 | a bug |

- A text without a verdict stays withheld. moltd tries it three times, with a
  growing pause between; once another text got a verdict, at most 300 s are left
  of it. Then it stays `failed` until a member asks for a new
  check or releases it, in the window or through their agent (`check_again`,
  `check_release`).
- Claude can refuse to judge a text at all. That is no verdict either, never
  REJECTED.
- Any error of the model server ends the run at once. So do three texts in a row
  without a verdict that moltd took.
- By hand it prints `without_word`, texts the model gave no verdict on;
  `settled`, texts withdrawn or judged meanwhile, which is no fault; and
  `not_taken`, verdicts moltd refused for another reason.
- The program prints counts and errors, never a key or a text, and writes no
  file.
