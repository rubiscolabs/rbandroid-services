#!/bin/bash
# tools/oracle/cts-run.sh MODULE [CLASS...] --target ref|ours [--timeout S] [--all-classes REGEX] [--max-classes N]   (see cts-run.py)
exec python3 "$(dirname "$0")/cts-run.py" "$@"
