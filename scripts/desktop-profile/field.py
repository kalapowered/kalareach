"""Prints one field of a JSON document read on standard input: field.py <key> [<key>...] walks the keys."""
import json
import sys

try:
    value = json.load(sys.stdin)
    for key in sys.argv[1:]:
        value = value[key]
except (ValueError, KeyError, TypeError):
    sys.exit(1)
print(value)
