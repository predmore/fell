# Fell screenshots on origin/main

`e4055de5a0303663c07885baf842672b5c40c56a` · demo inbox and disposable first-run profiles · isolated Fell VM

Compared with the before captures from `e6c731cb454e9a459e3ea660648702527919129d`.

Dark uses Tokyo Night at 1440 × 900, light uses Catppuccin Latte at 1440 × 900, and narrow uses Tokyo Night at 760 × 900.

- [Dark contact sheet](dark-contact-sheet.png) · [Dark before/after sheet](dark-before-after.png)
- [Light contact sheet](light-contact-sheet.png) · [Light before/after sheet](light-before-after.png)
- [Narrow contact sheet](narrow-contact-sheet.png) · [Narrow before/after sheet](narrow-before-after.png)

| State | What the frame shows and how to reach it | Dark | Light | Narrow |
| --- | --- | --- | --- | --- |
| 01 | Launch and wait for Inbox. The selected newsletter previews automatically in split view. | [dark](dark-01-inbox.png) | [light](light-01-inbox.png) | [narrow](narrow-01-inbox.png) |
| 01a | In the light pass, capture during launch before the HTML card paints. The newsletter snippet sits above a large placeholder. | — | [light](light-01a-inbox-web-preview-loading.png) | — |
| 02 | `j j`. Mira is selected, with unread dots and a read Offsite row visible. | [dark](dark-02-list-selection.png) | [light](light-02-list-selection.png) | [narrow](narrow-02-list-selection.png) |
| 03 | Select “Sent copies in the thread” with `gg 4j`, then press `Enter`. Two collapsed messages sit above the focused third message. | [dark](dark-03-thread-reader.png) | [light](light-03-thread-reader.png) | [narrow](narrow-03-thread-reader.png) |
| 03b | With the reader focused on “Sent copies in the thread”, press `k`. A focus accent marks the collapsed Sent message. | [dark](dark-03b-thread-reader-collapsed-focus.png) | [light](light-03b-thread-reader-collapsed-focus.png) | [narrow](narrow-03b-thread-reader-collapsed-focus.png) |
| 04 | On Northpine, press `Enter`, then `9 Ctrl-d`. The newsletter footer and fixed quick-reply bar are visible. | [dark](dark-04-reader-reply.png) | [light](light-04-reader-reply.png) | [narrow](narrow-04-reader-reply.png) |
| 05a | With Mira selected, press `c`. A new compose window opens with focus in To. | [dark](dark-05a-compose-new.png) | [light](light-05a-compose-new.png) | [narrow](narrow-05a-compose-new.png) |
| 05b | On “Re: Pier lanterns”, press `r`. Compose opens with the recipient and subject filled and the quoted original collapsed. | [dark](dark-05b-compose-reply.png) | [light](light-05b-compose-reply.png) | [narrow](narrow-05b-compose-reply.png) |
| 05c | From a new compose window, press `Tab` three times from To. The Subject field has keyboard focus. | [dark](dark-05c-compose-subject-focus.png) | [light](light-05c-compose-subject-focus.png) | [narrow](narrow-05c-compose-subject-focus.png) |
| 06 | `/`, type `cabin`. The focused search shows a single conversation row, with a highlighted subject match and Sent next to the date. | [dark](dark-06-search-results.png) | [light](light-06-search-results.png) | [narrow](narrow-06-search-results.png) |
| 06b | `/`, type `lodge`. The search field retains keyboard focus and the reader has no quick-reply bar. | [dark](dark-06b-search-lodge-focused.png) | [light](light-06b-search-lodge-focused.png) | [narrow](narrow-06b-search-lodge-focused.png) |
| 06c | From the focused `lodge` search, press `Alt-l`. The reader takes focus and the quick-reply bar is visible. | [dark](dark-06c-search-lodge-reader.png) | [light](light-06c-search-lodge-reader.png) | [narrow](narrow-06c-search-lodge-reader.png) |
| 07a | `g f`. The folder picker shows Inbox, Sent, Drafts, Archive, Spam and Trash. | [dark](dark-07a-folder-picker.png) | [light](light-07a-folder-picker.png) | [narrow](narrow-07a-folder-picker.png) |
| 07b | `l`. The picker lists labels that can be applied to the selected conversation. | [dark](dark-07b-label-picker.png) | [light](light-07b-label-picker.png) | [narrow](narrow-07b-label-picker.png) |
| 07c | `g l`. The “Go to label” picker lists design, travel and work. | [dark](dark-07c-label-list-picker.png) | [light](light-07c-label-list-picker.png) | [narrow](narrow-07c-label-list-picker.png) |
| 07d | `g l`, type `work`, press `Enter`. The list shows only conversations tagged work. | [dark](dark-07d-label-list.png) | [light](light-07d-label-list.png) | [narrow](narrow-07d-label-list.png) |
| 08 | `:`, wait for the palette, then type `arch`. Archive is the first match. | [dark](dark-08-command-palette.png) | [light](light-08-command-palette.png) | [narrow](narrow-08-command-palette.png) |
| 09a | `Space`, then wait for the grouped bindings to appear above the status bar. | [dark](dark-09a-which-key.png) | [light](light-09a-which-key.png) | [narrow](narrow-09a-which-key.png) |
| 09b | `?`. The Keys overlay opens to Navigation. | [dark](dark-09b-help.png) | [light](light-09b-help.png) | [narrow](narrow-09b-help.png) |
| 10a | `Space ,`. The settings index opens with Accounts selected. | [dark](dark-10a-settings-index.png) | [light](light-10a-settings-index.png) | [narrow](narrow-10a-settings-index.png) |
| 10b | `Space , Enter`. Accounts shows Add account in the demo. | [dark](dark-10b-settings-accounts.png) | [light](light-10b-settings-accounts.png) | [narrow](narrow-10b-settings-accounts.png) |
| 10c | `Space , j Enter`. Appearance shows theme, font size, density, pane split, agent panel width and motion. | [dark](dark-10c-settings-appearance.png) | [light](light-10c-settings-appearance.png) | [narrow](narrow-10c-settings-appearance.png) |
| 11a | Open a fresh sandbox profile. The provider chooser shows Proton Mail Bridge, its offline hint and Other IMAP account. | [dark](dark-11a-onboarding-provider.png) | [light](light-11a-onboarding-provider.png) | [narrow](narrow-11a-onboarding-provider.png) |
| 11b | Press `Enter` with Proton Mail Bridge selected to open the Bridge account-details form. | [dark](dark-11b-onboarding-bridge.png) | [light](light-11b-onboarding-bridge.png) | [narrow](narrow-11b-onboarding-bridge.png) |
| 11c | From the provider chooser, press `Shift-Tab` to focus Other IMAP account, then `Enter` to open the Generic IMAP account-details form. | [dark](dark-11c-onboarding-imap.png) | [light](light-11c-onboarding-imap.png) | [narrow](narrow-11c-onboarding-imap.png) |
| 11d | Enter a placeholder email and password in Generic IMAP details and activate Continue. The form shows incoming and outgoing server fields. | [dark](dark-11d-onboarding-server-settings.png) | [light](light-11d-onboarding-server-settings.png) | [narrow](narrow-11d-onboarding-server-settings.png) |
| 12 | `Space a p`. The first-use harness selector opens. It occupies the full pane at 760 px. | [dark](dark-12-agent-panel.png) | [light](light-12-agent-panel.png) | [narrow](narrow-12-agent-panel.png) |
| 13a | On Mira’s Inbox thread, press `e`. It leaves Inbox and the status bar shows “Archived · u”. | [dark](dark-13a-archive-toast.png) | [light](light-13a-archive-toast.png) | [narrow](narrow-13a-archive-toast.png) |
| 13b | `u`. The Mira thread returns to Inbox and the status bar shows “Moved back”. | [dark](dark-13b-undo-toast.png) | [light](light-13b-undo-toast.png) | [narrow](narrow-13b-undo-toast.png) |
| 14a | `g z`. The header shows Snoozed and the list shows “Nothing snoozed” with a short explanation. | [dark](dark-14a-empty-folder.png) | [light](light-14a-empty-folder.png) | [narrow](narrow-14a-empty-folder.png) |
| 14b | `/`, type `zzznoresults`. The empty state shows “No mail matches” and the query. | [dark](dark-14b-empty-search.png) | [light](light-14b-empty-search.png) | [narrow](narrow-14b-empty-search.png) |
| 15 | `Space s`. The status bar shows “fixture · offline” and “No account is set up · run fell account setup”. | [dark](dark-15-offline-sync-notice.png) | [light](light-15-offline-sync-notice.png) | [narrow](narrow-15-offline-sync-notice.png) |
| 16a | At 760 px, press `gg 10j` in Inbox to select “Narrow window check” with only the list visible. | — | — | [narrow](narrow-16a-list-pane.png) |
| 16b | Press `Enter` on “Narrow window check”. The reader replaces the list. `Esc` returns to the list. | — | — | [narrow](narrow-16b-reader-pane.png) |

## Capture notes

- The headless compositor tiles Compose beside Inbox at 1440 px. At 760 px, Compose is fullscreen. Each compose window was closed with `Esc :q Enter`. Zero messages were sent.
- The fixtures are offline. Onboarding uses placeholder details and stops at Server settings. The agent panel reaches harness selection.
- The comparison sheets pair the original states by filename. States 03b, 05c, 06b and 06c are new captures.
- In [light 01a](light-01a-inbox-web-preview-loading.png), the newsletter snippet sits at the top of a mostly blank preview with no visible loading label. The [HTML card](light-01-inbox.png) replaces it without input.
- [New compose](dark-05a-compose-new.png) shows “Tessa” and the sender address. [Reply compose](dark-05b-compose-reply.png) from the same demo account shows only the address. [Issue #907](https://github.com/predmore/fell/issues/907)
- [Searching for cabin](dark-06-search-results.png) ranks a Sent message and the conversation row loses the unread dot even though its Inbox reply is still unread. The dot is visible on the same conversation in [Inbox](dark-02-list-selection.png). [Issue #909](https://github.com/predmore/fell/issues/909)
