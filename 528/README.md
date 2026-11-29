# Consented image handoff

Tokyo Night and Catppuccin Latte use 1280×900. The narrow Tokyo Night case uses 490×900. Each run starts on a fresh demo profile with a synthetic verified sender and an image server isolated in the clone’s network namespace. The server delays the map by 1.2 seconds. The source includes a dot segment, and both renderers address the canonical `/map.png`.

Each run opens the cabin message, grants sender permission with `I`, waits for the native map, and presses `w`. The allowed Web snapshot arrives with the map in view. The clips and strips use a 5× slowed motion clock. In each run, switching back to native, revoking permission, and switching to Web leaves the map blocked. Granting permission again fetches a fresh image.

| Checkpoint | Requests in each run |
| --- | ---: |
| Before consent | 0 |
| After the native map appears | 1 |
| After switching to Web | 1 |
| After revoking and switching again | 1 |
| After granting fresh consent in Web | 2 |

The [previous main captures](https://github.com/predmore/fell/tree/50039b2a93e20a7da44bdfecc75fb9b36bbb4313/111/final-acceptance/after-cold-fixes) log two requests during the first handoff. See the `handoff-dark`, `handoff-light` and `handoff-narrow` directories there for the before screenshots, recordings, and request logs.
