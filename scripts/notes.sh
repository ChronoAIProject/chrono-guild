#!/bin/sh
# Notes once a second what this Linux machine and the test database wait for. CI prints it when a suite fails.
# io, cpu and mem: percent of the last 10 seconds in which something waited for them. Memory of MongoDB in MB.
while :; do
	set -- "$(date -u +%T)"
	for what in io cpu memory; do
		set -- "$@" "$what=$(sed -n 's/^some avg10=\([0-9.]*\).*/\1/p' /proc/pressure/$what)"
	done
	id=$(docker ps -q --no-trunc -f name=mongodb 2>/dev/null)
	group=/sys/fs/cgroup/system.slice/docker-$id.scope
	if [ -n "$id" ] && [ -d "$group" ]; then
		for what in current swap.current; do
			set -- "$@" "mongodb.$what=$(($(cat "$group/memory.$what") >> 20))"
		done
		set -- "$@" "limit_hits=$(sed -n 's/^max //p' "$group/memory.events")"
	fi
	echo "$@"
	sleep 1
done
