#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The lab scripts keep keys in private files and listen on loopback only.

    python3 scripts/test_lab_scripts.py
"""

import os
import re
import stat
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True

import gui_walk  # noqa: E402
import vault_lab  # noqa: E402

SELF = os.path.basename(__file__)
TOKEN = "not-a-real-key"


def sources():
    for name in sorted(os.listdir(HERE)):
        path = os.path.join(HERE, name)
        if name != SELF and os.path.isfile(path):
            with open(path, encoding="utf-8") as f:
                yield name, f.read()


def mode(path):
    return stat.S_IMODE(os.stat(path).st_mode)


class LabScripts(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = tmp.name
        old = os.umask(0o022)
        self.addCleanup(os.umask, old)

    def test_a_lab_file_is_private_and_never_written_through_a_link(self):
        path = os.path.join(self.dir, "config.toml")
        vault_lab.write_private(path, "a")
        self.assertEqual(mode(path), 0o600)
        target, link = os.path.join(self.dir, "target"), os.path.join(self.dir, "link")
        os.symlink(target, link)
        with self.assertRaises(OSError):
            vault_lab.write_private(link, "a")
        self.assertFalse(os.path.exists(target))

    def test_the_lab_directory_is_private(self):
        lab = os.path.join(self.dir, "lab")
        args = mock.Mock(seats=1, complainer=None, founder_headless=True, relay="ws://127.0.0.1:3")
        with mock.patch.multiple(
            vault_lab,
            LAB=lab,
            STATE=os.path.join(lab, "lab.json"),
            binary_is_fresh=lambda: (True, ""),
            spawn=mock.Mock(side_effect=InterruptedError),
        ), self.assertRaises(InterruptedError):
            vault_lab.cmd_up(args)
        self.assertEqual(mode(lab), 0o700)
        self.assertEqual(mode(os.path.join(lab, vault_lab.FOUNDER)), 0o700)

    def test_the_lab_seat_gets_its_key_by_file_and_listens_on_loopback(self):
        seat = {"dir": self.dir, "port": 1, "tcp": 2}
        state = {"seats": {"s1": seat}, "relay": "ws://127.0.0.1:3", "token": TOKEN}
        with mock.patch.object(vault_lab.subprocess, "Popen") as popen:
            popen.return_value.pid = 1
            vault_lab.write_config(state, "s1")
            vault_lab.spawn(state, "s1")
        self.check_start(popen, os.path.join(self.dir, "config.toml"), TOKEN)

    def test_the_walk_node_gets_its_key_by_file_and_listens_on_loopback(self):
        with mock.patch.object(gui_walk.subprocess, "Popen") as popen:
            gui_walk.spawn_moltd("a", self.dir, 1, "ws://127.0.0.1:3")
        self.check_start(popen, os.path.join(self.dir, "a.toml"), gui_walk.TOKEN)

    def check_start(self, popen, config, token):
        argv, env = popen.call_args.args[0], popen.call_args.kwargs["env"]
        self.assertFalse([a for a in argv if token in a], "on the command line")
        self.assertFalse([k for k, v in env.items() if token in v], "in the environment")
        with open(config, encoding="utf-8") as f:
            text = f.read()
        self.assertIn(token, text)
        self.assertIn('allow = "127.0.0.1"', text)
        self.assertEqual(mode(config), 0o600)
        for i, arg in enumerate(argv):
            if arg == "--mcp-tcp":
                self.assertTrue(argv[i + 1].startswith("127.0.0.1:"), argv[i + 1])

    def test_no_script_names_a_fixed_temp_path_or_an_open_listener(self):
        for name, text in sources():
            code = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
            for bad in (r"0\.0\.0\.0", r"\[::\]", r"mktemp\(\)", r"[\"'= ]/tmp/", r"/var/tmp"):
                self.assertIsNone(re.search(bad, code), f"{name}: {bad}")
            for host in re.findall(r"(?:bind|create_connection)\(\((\"[^\"]*\"|\w+)", code):
                self.assertEqual(host, '"127.0.0.1"', name)


if __name__ == "__main__":
    unittest.main()
