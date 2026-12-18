# #944: unitless reader line heights and the leading nested list

Fixture: `native-wrapping-headings` (new in `crates/fell-render/fixtures/`), a colourless personal message with a wrapping `h1` and `h2`, a body paragraph that wraps over several lines, a list item that wraps, and list items that open with a nested list. Open it with `fell --fixture native-wrapping-headings`; `w` toggles the web view. Tokyo Night, isolated `fell-dev` session.

| State | Before (main `174d6dbd` reader code with this fixture) | After |
| --- | --- | --- |
| Web view, 760 × 900: the wrapped `h1` no longer draws over its first line | [before/760-web.png](before/760-web.png) | [after/760-web.png](after/760-web.png) |
| Web view, 1440 × 900: one-line headings keep their size with a 1.25 pitch | [before/1440-web.png](before/1440-web.png) | [after/1440-web.png](after/1440-web.png) |
| Native reader, 760 × 900: unchanged (byte-identical) | [before/760-native.png](before/760-native.png) | [after/760-native.png](after/760-native.png) |
| Native reader, 1440 × 900: unchanged (byte-identical) | [before/1440-native.png](before/1440-native.png) | [after/1440-native.png](after/1440-native.png) |

The nested lists that open an item sit on their parent's marker line in both the native reader and the web view, before and after. A WebKit test now pins that the native reader, the snapshot and the height estimate agree for that case.
