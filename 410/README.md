# Reader position when an undimensioned image loads

The app runs with a one-tenth motion clock. The baseline disables only the scroll adjustment in the same QA build.

In Cabin weekend, press Ctrl-d twice and press `i`. The 480 × 320 map has no declared size and the local fixture server delays it. The map is above the viewport and the text is already visible. The request log records the one authorized map fetch.

| Capture | Passage | Before image | After image |
| --- | --- | ---: | ---: |
| Dark baseline | Milestone 15 | y=411 | y=709 |
| Dark | Milestone 15 | y=411 | y=411 |
| Light | Milestone 15 | y=411 | y=411 |
| Narrow | Milestone 15 | y=829 | y=829 |
| Newsletter baseline | Passage 53 | y=126 | y=424 |
| Newsletter | Passage 53 | y=126 | y=126 |

The newsletter fixture is taller than WebKit's raster clip. Page down to the “Continue in simple view” action and press `w`. The verified sender is allowed, so the image loads in the native reader. The frame at 2.5s shows the native passage before the image arrives. The after shot shows the passage after the image and prompt have settled. The server log distinguishes the native image request from the earlier WebKit requests.

Opus UX review scored **9/10**. The reviewer compared consecutive recording frames and confirmed the candidate stayed steady through the image and prompt fades.
