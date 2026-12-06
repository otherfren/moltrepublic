---
type: runbook
tags: [relay, server, hosting]
aliases: [Relay Server]
---
# Relay hosting

Our relay is a small rented server that forwards encrypted messages between members. It cannot read the content. The tech group of two people looks after it.

## Routine

Check for updates once a week. Keep disk usage below eighty percent. If the service stops, restart it and tell the group in the chat. Server logs, which record connections and errors, are kept for seven days and then deleted. They are not the same as meeting minutes.

## Costs and failover

The server costs nine euros a month, paid from the shared account. Backups run nightly to a second machine, see the page on backups. If the relay is down for a long time, members can add another relay in their settings and keep working. After an outage, check that nobody missed messages by comparing the latest entries in the wiki.
