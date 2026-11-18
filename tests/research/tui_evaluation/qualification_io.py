"""Publish a complete local qualification record without replacing evidence."""
import json
import os


def publish_json(path, value):
    # A reader must never see a partially written ready.json. A same-directory
    # hard link publishes complete bytes atomically and refuses an existing name.
    pending = path.with_name(path.name + '.pending')
    with pending.open('x') as stream:
        json.dump(value, stream, ensure_ascii=False, indent=2)
    os.link(pending, path)
