#!/bin/sh
# Prints the test suites of one share, the longest first: share.sh <share, from 0> <of>
# Every file in crates/*/tests is in exactly one share. The seconds only make the shares equally long, so a
# new suite needs no entry here unless it takes long.
set -eu
cd "$(dirname "$0")/.."
ls crates/*/tests/*.rs | sed 's|.*/||; s|\.rs$||' | awk '
	BEGIN {
		split("agreement 300 organizations 160 replicas 128 review5_cache 117 outage 86 period 82 runner 80 new_owner 134 erasure 68 " \
			"review5_rerun 65 messages 50 retention 50 review5_fencing 47 keys 45 bodies 44 sign_in 41 valkey 41 board 39 " \
			"streams 37 stops 36 products 35 failover 24 review5_sign_in 21", list, " ")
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
