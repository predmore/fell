"""Throwaway evidence patch for #966's last round.

Ada's colourless Gmail cabin reply opens with an h1 inside Gmail's wrapper
and carries h3 to h6. Priya's colourless Outlook venue message opens with an
h1 as the body's first element.

Usage: python3 levels-patch.py CHECKOUT [revert]
"""
import sys

path = sys.argv[1] + "/crates/fell/src/fixtures.rs"
text = open(path).read()
pairs = [
    ('<div dir="ltr"><div>Tessa,</div>', '<div dir="ltr"><h1>Cabin weekend</h1><div>Tessa,</div>'),
    ("A few things before we go:</div><ul>", "</div><h3>Before we go</h3><ul>"),
    ("</ul><div>The map is below", "</ul><h4>Getting there</h4><div>The map is below"),
    (
        "if you want to check the dates.</div>",
        "if you want to check the dates.</div><h5>Food</h5><div>Maya brings dinner on Friday, and we sort the rest.</div>"
        "<h6>Driving</h6><div>I can take three in my car.</div>",
    ),
    (
        'const VENUE_FIRST_HTML: &str = r#"<div style="font-family:Aptos,sans-serif;font-size:12pt">Two options',
        'const VENUE_FIRST_HTML: &str = r#"<h1>Venue for the launch</h1><div style="font-family:Aptos,sans-serif;font-size:12pt">Two options',
    ),
]
if len(sys.argv) > 2:
    pairs = [(b, a) for a, b in pairs]
for a, b in pairs:
    assert text.count(a) == 1, a
    text = text.replace(a, b)
open(path, "w").write(text)
