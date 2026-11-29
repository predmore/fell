#!/usr/bin/env python3
"""Minimal wlr virtual pointer client for headless sway evidence capture.

Usage: vptr.py WIDTH HEIGHT CMD...
  CMD: move X Y | down | up | sleep SECONDS | drag X1 Y X2 STEPS SECONDS
Reads WAYLAND_DISPLAY / XDG_RUNTIME_DIR from the environment.
"""
import os
import socket
import struct
import sys
import time

BTN_LEFT = 0x110


class Wl:
    def __init__(self):
        path = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"])
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(path)
        self.next_id = 2
        self.buf = b""

    def new_id(self):
        i = self.next_id
        self.next_id += 1
        return i

    def send(self, obj, opcode, payload=b""):
        size = 8 + len(payload)
        self.sock.sendall(struct.pack("<II", obj, (size << 16) | opcode) + payload)

    @staticmethod
    def string(s):
        data = s.encode() + b"\0"
        pad = (4 - len(data) % 4) % 4
        return struct.pack("<I", len(data)) + data + b"\0" * pad

    def roundtrip(self):
        cb = self.new_id()
        self.send(1, 0, struct.pack("<I", cb))  # wl_display.sync
        events = []
        while True:
            while len(self.buf) < 8:
                self.buf += self.sock.recv(4096)
            obj, word = struct.unpack("<II", self.buf[:8])
            size = word >> 16
            while len(self.buf) < size:
                self.buf += self.sock.recv(4096)
            msg, self.buf = self.buf[:size], self.buf[size:]
            events.append((obj, word & 0xFFFF, msg[8:]))
            if obj == cb:
                return events


def main():
    width, height = int(sys.argv[1]), int(sys.argv[2])
    cmds = sys.argv[3:]
    wl = Wl()
    registry = wl.new_id()
    wl.send(1, 1, struct.pack("<I", registry))  # get_registry
    manager_name = None
    for obj, op, body in wl.roundtrip():
        if obj == registry and op == 0:
            name, = struct.unpack("<I", body[:4])
            length, = struct.unpack("<I", body[4:8])
            iface = body[8:8 + length - 1].decode()
            if iface == "zwlr_virtual_pointer_manager_v1":
                manager_name = name
    if manager_name is None:
        sys.exit("no zwlr_virtual_pointer_manager_v1")
    manager = wl.new_id()
    wl.send(registry, 0, struct.pack("<I", manager_name)
            + Wl.string("zwlr_virtual_pointer_manager_v1") + struct.pack("<II", 1, manager))
    pointer = wl.new_id()
    wl.send(manager, 0, struct.pack("<II", 0, pointer))  # create_virtual_pointer(seat=null)
    wl.roundtrip()

    def ms():
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def move(x, y):
        wl.send(pointer, 1, struct.pack("<IIIII", ms(), int(x), int(y), width, height))
        wl.send(pointer, 4)
        wl.roundtrip()

    def button(pressed):
        wl.send(pointer, 2, struct.pack("<III", ms(), BTN_LEFT, 1 if pressed else 0))
        wl.send(pointer, 4)
        wl.roundtrip()

    i = 0
    while i < len(cmds):
        c = cmds[i]
        if c == "move":
            move(cmds[i + 1], cmds[i + 2]); i += 3
        elif c == "down":
            button(True); i += 1
        elif c == "up":
            button(False); i += 1
        elif c == "click":
            button(True); time.sleep(0.05); button(False); i += 1
        elif c == "sleep":
            time.sleep(float(cmds[i + 1])); i += 2
        elif c == "drag":
            x1, y, x2, steps, secs = int(cmds[i + 1]), int(cmds[i + 2]), int(cmds[i + 3]), int(cmds[i + 4]), float(cmds[i + 5])
            move(x1, y); time.sleep(0.15); button(True); time.sleep(0.1)
            for s in range(1, steps + 1):
                move(x1 + (x2 - x1) * s / steps, y)
                time.sleep(secs / steps)
            time.sleep(0.1); button(False); i += 6
        else:
            sys.exit(f"unknown command {c}")
    wl.send(pointer, 8)  # destroy
    wl.roundtrip()


if __name__ == "__main__":
    main()
