#!/bin/sh
# Makes a certificate authority and a Valkey certificate for this machine, once. They protect nothing.
set -eu
cd "$(dirname "$0")/.."
dir=target/dev-tls
[ -f $dir/server.crt ] && exit 0
mkdir -p $dir
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -subj "/CN=Guild development" \
	-addext "basicConstraints=critical,CA:TRUE" -keyout $dir/ca.key -out $dir/ca.crt 2>/dev/null
openssl req -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout $dir/server.key -out $dir/server.csr 2>/dev/null
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\n' > $dir/server.ext
openssl x509 -req -in $dir/server.csr -CA $dir/ca.crt -CAkey $dir/ca.key -CAcreateserial -days 3650 \
	-extfile $dir/server.ext -out $dir/server.crt.new 2>/dev/null
# The container's user is another one, and it must read the key.
chmod 644 $dir/server.key
mv $dir/server.crt.new $dir/server.crt
