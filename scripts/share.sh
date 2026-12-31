#!/bin/sh
# Prints the test suites of one share, the longest first: share.sh <share, from 0> <of>
# Every file in crates/*/tests is in exactly one share, except those of program-engine, which has a job of its
# own on both platforms. The seconds only make the shares equally long, so a new suite needs no entry here
# unless it takes long.
set -eu
cd "$(dirname "$0")/.."
ls crates/*/tests/*.rs | grep -v '^crates/program-engine/' | sed 's|.*/||; s|\.rs$||' | awk '
	BEGIN {
		split("erasure 430 board 248 runner 179 organizations 163 outage 160 old_transactions 139 " \
			"queues 134 new_owner 131 review5_cache 124 streams 108 replicas 86 period 76 teams 70 inbox 68 " \
			"retention 61 review5_rerun 58 sizes 56 keys 54 update 49 messages 48 bodies 46 review5_fencing 46 " \
			"pool 43 valkey 41 sign_in 39 stops 34 workspaces 32 outbox 29 pushes 28 triggers 26 tenants 23 " \
			"commands 22 contract_runs 22 access 20 failover 20 contracts 9", list, " ")
		for (i = 1; i in list; i += 2) seconds[list[i]] = list[i + 1]
	}
	{ print ($1 in seconds ? seconds[$1] : 12), $1 }
' | sort -k1,1nr -k2 | awk -v share="$1" -v of="$2" '
	{
		least = 0
		for (i = 1; i < of; i++) if (sum[i] + 0 < sum[least] + 0) least = i
		sum[least] += $1
		if (least == share) print $2
	}
'
