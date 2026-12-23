#!/bin/sh
# The runner must know of a program before it starts, or nobody ends it if the runner dies now. A shell starts
# fast enough to see it.
[ -f "../../processes/$GUILD_RUNNER_PROGRAM.json" ] || { echo "it is not on record" >&2; exit 1; }
exec "$(dirname "$0")/agent.py" "$@"
