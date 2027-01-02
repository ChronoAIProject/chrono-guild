# Practise a restore

For whoever runs Guild. A backup is older than some erasures, so a restore can bring back people who were erased. Here you do the whole thing once with made-up people on your own machine. You back up, erase a person, restore the old backup, apply the list of erasures, check that nothing of the person is left, and serve again.

Once the program is built, it takes less than three minutes. [The times](#how-long-it-takes) are at the end. Then do [the same on your own installation](deployment.md#test-a-restore) with a real backup and the real key.

You need Docker with Compose, Rust, curl, OpenSSL and jq, and a checkout of the repository. Run everything from its root in one shell, with bash or zsh. The mock used here is the real service with a sign-in that believes everyone.

## 1. Start a database and Guild

```sh
scripts/dev-tls.sh
docker compose up -d --wait
cargo build --release -p guild-service

export GUILD_MONGODB_URL="mongodb://127.0.0.1:${GUILD_TEST_MONGODB_PORT:-28200}/?directConnection=true"
export GUILD_MOCK_KEY=practice GUILD_LISTEN=127.0.0.1:28280
# The other commands need the same key in the form that a real installation uses.
export GUILD_MASTER_KEYS="1:$(printf %s "$GUILD_MOCK_KEY" | openssl dgst -sha256 -binary | base64)"

export GUILD_MONGODB_DATABASE=practice
target/release/guild mock 2> live.log &
until curl -sf "http://$GUILD_LISTEN/readyz"; do sleep 1; done
```

## 2. Let somebody work

Bob is a member, and he writes about himself.

```sh
call() {
	curl -sS -X "$2" "http://$GUILD_LISTEN/v1/$3" -H "Authorization: Bearer dev-person-$1" \
		-H "Idempotency-Key: $(uuidgen)" -H 'Content-Type: application/json' "${@:4}"
}
workspace=$(call alice POST workspaces \
	--data '{"name": "Practice", "key_prefix": "PRA", "owner": {"type": "person", "id": "alice"}}' | jq -r .id)
call alice PUT "workspaces/$workspace/members/bob" \
	--data '{"role": "member", "display_name": "Bob Example"}' | jq .display_name
call bob POST "workspaces/$workspace/work-items" \
	--data '{"title": "Call Bob Example back", "goal": "Bob Example waits for an answer"}' | jq .title
```

## 3. Back up

```sh
docker compose exec -T mongodb mongodump --port "${GUILD_TEST_MONGODB_PORT:-28200}" \
	--db practice --archive --gzip --quiet > backup.gz
ls -l backup.gz
```

## 4. Erase the person, withdraw a test image and save both lists

Root is a platform administrator in the mock. The erasure takes a little more than two minutes, because Guild looks at everything a second time after two.

```sh
call alice DELETE "workspaces/$workspace/members/bob" | jq .active
erasure=$(call root POST admin/erasures \
	--data "{\"workspace_id\": \"$workspace\", \"member\": \"bob\", \"erase_text\": true}" | jq -r .id)
until [ "$(call root GET "admin/erasures/$erasure" | jq -r .state)" = done ]; do sleep 5; done
target/release/guild erasures export --file list
cat list
target/release/guild builder withdraw 0123456789abcdef0123456789abcdef01234567
target/release/guild builder list > withdrawals
```

The list has one line for the erasure and a last line with their number, a digest and the time.

## 5. Lose the database, and restore the old backup

Guild ends, and the backup from before the erasure comes back under another name.

```sh
kill %1 && wait %1
docker compose exec -T mongodb mongorestore --port "${GUILD_TEST_MONGODB_PORT:-28200}" \
	--nsFrom 'practice.*' --nsTo 'restored.*' --archive --gzip --quiet < backup.gz
export GUILD_MONGODB_DATABASE=restored
target/release/guild show --kind members --key "$workspace/bob" --by practice | jq .member.display_name
```

It prints `"Bob Example"`. The restored database knows Bob again, so nobody may serve it yet.

## 6. Apply the list

Try half of the list first. The command refuses it and changes nothing.

```sh
head -n 1 list > half
target/release/guild erasures apply --file half
```

Then apply the whole list. It prints `workspaces with raised event numbers: 1`, because [no number may come twice](operations.md#event-numbers-after-a-restore). It ends with `erasures repeated: 1` and the time of the list. If someone was erased after that time, they are not in it, and you have to erase them again once Guild serves.

```sh
target/release/guild erasures apply --file list
target/release/guild keys
```

The second command says that the documents are sealed with the current key. If `apply` stops halfway, run it again. Guild does not start until every workspace has new event numbers and every erasure of the list has at least begun, and it says what is missing.

The backup also predates the withdrawal. The first command prints nothing. Reapply the saved withdrawal and check that the lists match. The final command prints nothing on success.

```sh
target/release/guild builder list
target/release/guild builder withdraw "$(cat withdrawals)"
target/release/guild builder list | diff withdrawals -
```

## 7. Check, and serve again

```sh
target/release/guild show --kind members --key "$workspace/bob" --by practice

export GUILD_ENVIRONMENT=restored
target/release/guild mock 2> restored.log &
until curl -sf "http://$GUILD_LISTEN/readyz"; do sleep 1; done
call root POST admin/people/workspaces --data '{"subject": "bob"}' | jq .items
call alice GET "workspaces/$workspace/members" | jq -c '.items[] | [.display_name, .active]'
call alice GET "workspaces/$workspace/work-items" | jq -c '.items[] | .title'
```

The first command says `there is no such document`. Then Guild finds no records of Bob, shows an `Erased person` in his place, and the title of his work item is `Erased`.

With Valkey, give a restored database an empty one or another `GUILD_ENVIRONMENT`, so that nothing from before the restore stays there.

## 8. Clean up

```sh
kill %1 && wait %1
docker compose down
rm -f backup.gz list half withdrawals live.log restored.log
unset GUILD_MASTER_KEYS GUILD_MOCK_KEY GUILD_MONGODB_DATABASE GUILD_MONGODB_URL GUILD_ENVIRONMENT GUILD_LISTEN
```

## How long it takes

These are the times of one run on a laptop, with the handful of records from this page.

| Step | Seconds |
| --- | --- |
| Start a database and Guild | 7 |
| Back up | 0.2 |
| Erase the person, and store the list | 126 |
| Restore the old backup | 1 |
| Apply the list, and check the key | 0.3 |
| Check, and serve again | 1 |

On a real installation, the backup and the restore grow with the size of the database. `apply` grows with the number of erasures and with the size of the workspaces they belong to. Write your own times down when you [test a restore](deployment.md#test-a-restore).
