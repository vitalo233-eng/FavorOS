#!/usr/bin/env python3
"""Kept for old habits: `tools/po.py crates/<crate>` = `tools/i18n.py build <crate>`.
Translations now live in i18n/<code>.tsv for every language (see tools/i18n.py)."""
import os, subprocess, sys
crate = os.path.basename(sys.argv[1].rstrip("/")) if len(sys.argv) > 1 else None
sys.exit(subprocess.call([sys.executable, os.path.join(os.path.dirname(__file__), "i18n.py"), "build"] + ([crate] if crate else [])))
