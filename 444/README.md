# Offscreen image feedback

Open the incoming Cabin weekend reply by searching for `headlamp`. Page down twice so the image banner is above the viewport. Press `i` to load the map. The server runs in an isolated network namespace and waits 2.2 seconds before responding. Each sample has the request log before the key and after the response.

| Capture | What appears |
| --- | --- |
| Dark baseline | The status bar stays on sync during the request |
| Dark | Loading images appears until the map arrives |
| Light | A 404 shows the retry key. Pressing `i` starts another request. A second 404 shows the repeated failure and the notice fades away |
| Narrow, 490 px | The loading label uses the shared status slot |
| Banner visible | The card acknowledges the load and the status bar keeps the sync line |

The reader pixels and OCR milestone positions were identical across the offscreen phases in dark, light and narrow captures. The logs show no map request before `i`. The recordings use a one-fifth motion clock. The baseline disables only the offscreen notice in the same QA build.

The first Opus UX review scored 8/10 because the retry key ran into its suffix. The corrected replay scored 9/10. The captures used feature commit `7a5590b9`. The feature diff was identical when rebased onto main as `39c4eb0e`.
