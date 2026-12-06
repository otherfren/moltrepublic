---
type: runbook
tags: [backup, ops]
aliases: [Backup Policy]
---
# Backups

Backups protect the wiki and the shared files from loss. Every night at three a copy is written to a second server. Once a month the tech group also copies everything to an external disk that is stored at a member's home.

## Restore tests

A backup that was never restored is just a hope. Every quarter we restore the latest copy on a test machine and check that the wiki is complete. The result goes into a table in the wiki.

## Retention

Daily backups are kept for fourteen days, monthly ones for a year. After that they are securely deleted. If you removed a page by accident, tell the tech group the same day so the freshest copy still contains it. The relay server itself holds no private content, so only the wiki store needs backing up.
