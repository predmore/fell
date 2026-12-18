# Collapsed-row dates at the header's 90% size (#948)

Before is `origin/main` at `928d0e11`. After is the `fix/collapsed-row-date-size` branch (`01f35efb`) on the same base. A fresh demo profile per size, Tokyo Night unless the row names Catppuccin Latte; minutes differ by a few between a pair. [`capture-dates.sh`](capture-dates.sh) reproduces them with `fell-dev`. Open "Q1 offsite: venue, budget and agenda" (row 12 of a fresh Inbox) and check the reader title.

| State | Keys | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- | --- |
| Oldest messages, with folded rows | `gg 9 Ctrl-u` | [Before](before/1440-thread12-top.png) · [After](after/1440-thread12-top.png) | [Before](before/1920-thread12-top.png) · [After](after/1920-thread12-top.png) | [Before](before/760-thread12-top.png) · [After](after/760-thread12-top.png) |
| Nerin Pell's message, folded rows below | `6gg zo` | [Before](before/1440-thread12-middle.png) · [After](after/1440-thread12-middle.png) | [Before](before/1920-thread12-middle.png) · [After](after/1920-thread12-middle.png) | [Before](before/760-thread12-middle.png) · [After](after/760-thread12-middle.png) |

Catppuccin Latte, Nerin Pell's message: [before](before/1440-latte-thread12-middle.png) · [after](after/1440-latte-thread12-middle.png).

[SHA-256 manifest](SHA256SUMS).
