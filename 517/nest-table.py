import re
import sqlite3
import sys
import zlib

with sqlite3.connect(sys.argv[1]) as db:
    row = ("rows@fell.test",)
    (stored,) = db.execute("SELECT html FROM message_bodies WHERE message_id=?", row).fetchone()
    html = zlib.decompress(stored, -15).decode()
    html, count = re.subn(r"(<table .*?</table>)", r"<blockquote>\1</blockquote>", html, flags=re.S)
    assert count == 1
    encoder = zlib.compressobj(wbits=-15)
    body = encoder.compress(html.encode()) + encoder.flush()
    db.execute("UPDATE message_bodies SET html=? WHERE message_id=?", (body, *row))
