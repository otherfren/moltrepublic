# Comparing chains between nodes

**Status: SUPERSEDED. An operators' how-to (2026-11), translated from the
German original. Since v0.0.18 `read_chain` returns `hash` and `prev` per
block, so the fingerprint below is no longer needed; compare the hashes.**

Goal: find the first height at which the chains of two nodes part.

## What each node prints

One line per block, newest first:

```
<height> <proposal id> <signers, alphabetical, joined by +> <kind> <fingerprint>
```

- **kind** is the field `kind` from `read_chain` (`applied`,
  `membership`, ...).
- **fingerprint** is the first 12 hex characters of SHA-256 over the field
  `payload`, as JSON with sorted keys and without ASCII escaping
  (`json.dumps(payload, sort_keys=True, ensure_ascii=False)`, UTF-8).

`read_chain` returned no block hash then. Signers and fingerprint stand in
for it: if both match, the block is the same.

## Script

The script needs only the own node's MCP access. Address and token come
from the environment, not from the script.

```python
# chain_dump.py - usage: MOLT_URL=... MOLT_TOKEN=... python3 -I chain_dump.py [count]
import json, hashlib, os, sys, urllib.request

def call(name, args):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": name, "arguments": args}}).encode()
    req = urllib.request.Request(os.environ["MOLT_URL"], data=body, headers={
        "Authorization": "Bearer " + os.environ["MOLT_TOKEN"],
        "Content-Type": "application/json",
        "Accept": "application/json, text/event-stream"})
    text = urllib.request.urlopen(req).read().decode()
    if text.startswith("event:") or "\ndata:" in text:  # SSE reply
        text = [l[5:] for l in text.splitlines() if l.startswith("data:")][-1]
    return json.loads(json.loads(text)["result"]["content"][0]["text"], strict=False)

n = int(sys.argv[1]) if len(sys.argv) > 1 else 20
blocks = sorted(call("read_chain", {"limit": 5000})["blocks"], key=lambda b: b["height"])
for b in reversed(blocks[-n:]):
    fp = hashlib.sha256(json.dumps(b.get("payload"), sort_keys=True,
                                   ensure_ascii=False).encode()).hexdigest()[:12]
    print(b["height"], b.get("proposal_id"), "+".join(sorted(b.get("signers") or [])),
          b.get("kind"), fp)
```

It also works by hand: call `read_chain` and note height, `proposal_id`,
`signers` and `kind` for the last 20 blocks. The fingerprint is optional
then.

## Comparison

1. Each node produces the list for the last 20 to 40 blocks.
2. Lay the lists side by side, from the bottom (old) to the top (new).
3. The first line that differs is the fork point.
   - **Another proposal id:** the nodes sealed different proposals at this
     height. That is a real fork.
   - **Same id, other signers:** the same decision with another signature
     list (an attestation variant). The block hash differs all the same,
     and every block above hangs on another predecessor.
   - **Same id, same signers, another fingerprint:** this should not
     happen and points to a defect in verification or serialization.

## Sharing

The list holds no keys and no content beyond proposal ids and member
names. It can be shared in the group chat or another way. While the nodes
are separated, a chat over MoltRepublic may not reach the others. Then
take a way outside MoltRepublic.
