#!/bin/sh
d="$AGY_STAND_IN"
printf '%s\n' "$@" > "$d/args"
pwd -P > "$d/cwd"
env > "$d/env"
IFS= read -r line; printf '%s\n' "$line" >> "$d/requests"; cat "$d/init.json"
IFS= read -r line; printf '%s\n' "$line" >> "$d/requests"
if [ -s "$d/fork.json" ]; then cat "$d/fork.json"; exit 0; fi
sleep 600 &
echo $! > "$d/grandchild"
wait
