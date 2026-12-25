# Pre-check of client text: what is not built

**Status: OPEN WORK.** What shipped:
[Consulate](../docs_archive/consulate/consulate.md), "Pre-check".
The executed plan:
[client_text_precheck.md](../docs_archive/consulate/client_text_precheck.md).

## Open

- Diplomacy (S9): a partner DAO's texts pass the same check. Verdict, digest and
  the two checker tools already carry a store (`consulate` | `diplomacy`); the
  gate, the queue and the window's release for the diplomacy store are missing.
  The gate has to cover `diplomacy_contacts` too: it shows each partner's last
  message.
