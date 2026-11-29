#!/usr/bin/env python3
"""Patch a seeded Fell sandbox so one inbox row shows a wide table between quoted prose.

Run this inside the Linux machine that owns the sandbox, after
`fell-dev sandbox 246 --demo` has seeded the mailbox and after that Fell
has been stopped. It does not start Fell.

The rainfall message (October readings) is left as the demo seeded it.
This replaces the single-message thread narrow@fell.test.
"""

from __future__ import annotations

import sqlite3
import sys
import time
import zlib
from pathlib import Path

ACCOUNT = "local"
RAINFALL_ID = "corpus-readings@fell.test"
TARGET_ID = "narrow@fell.test"
SUBJECT = "Quoted station table"
FROM_NAME = "Ola Brenne"
FROM_EMAIL = "ola@weather.example.org"
SNIPPET = "The gauge notes from last month are below."
HERE = Path(__file__).resolve().parent
HTML_PATH = HERE / "quoted-station-table.html"
PLAIN_PATH = HERE / "quoted-station-table.txt"


def raw_deflate(text: str) -> bytes:
    # Fell stores codec 1 as raw DEFLATE (miniz_oxide), not zlib or gzip.
    compressor = zlib.compressobj(level=6, wbits=-15)
    return compressor.compress(text.encode("utf-8")) + compressor.flush()


def raw_inflate(blob: bytes) -> str:
    return zlib.decompress(blob, wbits=-15).decode("utf-8")


def mailbox_path() -> Path:
    if len(sys.argv) > 1:
        return Path(sys.argv[1]).expanduser()
    return (
        Path.home()
        / ".local/share/fell-dev/profiles/246/data/fell/mail.db"
    )


def main() -> int:
    db = mailbox_path()
    if not db.is_file():
        print(
            f"no mailbox at {db}\n"
            "seed it first: fell-dev sandbox 246 --demo\n"
            "then stop Fell and run this script in that Linux machine",
            file=sys.stderr,
        )
        return 1
    html = HTML_PATH.read_text(encoding="utf-8")
    plain = PLAIN_PATH.read_text(encoding="utf-8")
    if "<table" not in html or "</blockquote>" not in html:
        print(f"{HTML_PATH} is not the quoted table", file=sys.stderr)
        return 1
    html_blob = raw_deflate(html)
    plain_blob = raw_deflate(plain)
    if raw_inflate(html_blob) != html or raw_inflate(plain_blob) != plain:
        print("deflate round-trip failed", file=sys.stderr)
        return 1

    conn = sqlite3.connect(f"file:{db}?mode=rw", uri=True, timeout=1.0)
    try:
        conn.execute("PRAGMA busy_timeout = 1000")
        rainfall = conn.execute(
            "SELECT subject FROM messages WHERE account_id = ? AND message_id = ?",
            (ACCOUNT, RAINFALL_ID),
        ).fetchone()
        if rainfall is None or rainfall[0] != "October readings":
            print(
                f"expected {RAINFALL_ID} subject 'October readings', got {rainfall}",
                file=sys.stderr,
            )
            return 1
        target = conn.execute(
            "SELECT subject FROM messages WHERE account_id = ? AND message_id = ?",
            (ACCOUNT, TARGET_ID),
        ).fetchone()
        if target is None:
            print(f"missing {TARGET_ID}; sandbox was not seeded", file=sys.stderr)
            return 1
        when = int(time.time()) + 86400
        with conn:
            updated = conn.execute(
                """
                UPDATE messages
                   SET subject = ?,
                       snippet = ?,
                       body_text = ?,
                       from_name = ?,
                       from_email = ?,
                       date_unix = ?,
                       unread = 1
                 WHERE account_id = ? AND message_id = ?
                """,
                (
                    SUBJECT,
                    SNIPPET,
                    plain.strip(),
                    FROM_NAME,
                    FROM_EMAIL,
                    when,
                    ACCOUNT,
                    TARGET_ID,
                ),
            ).rowcount
            bodies = conn.execute(
                """
                UPDATE message_bodies
                   SET codec = 1, html = ?, plain = ?, bulk_headers = ''
                 WHERE account_id = ? AND message_id = ?
                """,
                (html_blob, plain_blob, ACCOUNT, TARGET_ID),
            ).rowcount
        if updated != 1 or bodies != 1:
            print(
                f"patch touched messages={updated} bodies={bodies}; expected 1 and 1",
                file=sys.stderr,
            )
            return 1
        stored = conn.execute(
            "SELECT html FROM message_bodies WHERE account_id = ? AND message_id = ?",
            (ACCOUNT, TARGET_ID),
        ).fetchone()
        if stored is None or raw_inflate(stored[0]) != html:
            print("stored HTML does not match the fixture", file=sys.stderr)
            return 1
        still = conn.execute(
            "SELECT subject FROM messages WHERE account_id = ? AND message_id = ?",
            (ACCOUNT, RAINFALL_ID),
        ).fetchone()
        if still is None or still[0] != "October readings":
            print("rainfall row changed; refusing to leave the mailbox like that", file=sys.stderr)
            return 1
    except sqlite3.OperationalError as err:
        print(
            f"{db}: {err}\nFell still has the mailbox open. fell-dev stop, then patch again.",
            file=sys.stderr,
        )
        return 1
    finally:
        conn.close()
    print(f"patched {TARGET_ID} in {db}")
    print(f"left {RAINFALL_ID} as October readings")
    print("relaunch with: fell-dev sandbox 246 --demo")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
