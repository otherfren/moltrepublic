# Diplomacy: what is not built

**Status: OPEN WORK.** Specification of what shipped:
`docs_archive/diplomacy/diplomacy.md`.

## Open

- An outside review of the DAO key is recommended; it is no condition for
  shipping.
- **Telling partners of a pause or a switch-off.** Not decided; nothing is built.
  Medium use, small to medium effort.
  - Today a partner sees only an unconfirmed message. Paused, a DAO stores and
    receipts what comes and holds back its own; off, it drops what comes without
    a receipt.
  - Proposal: one more name each in the `Abilities` envelope
    (`engine/diplomacy/beside.rs`), and the partner shows it beside the contact.
    That is no new wire message: a build that does not know a name ignores it,
    v0.2.1 drops the whole envelope.
  - It goes out when the switch changes and every three days, at a switch-off
    only once more. `dip_hearers` names nobody while paused or off, so this needs
    an exception there. A word is believed for 30 days.
  - The DAO key does not sign the envelope, so one dishonest seat could claim a
    pause. It is only shown, and holds back or cancels nothing.
