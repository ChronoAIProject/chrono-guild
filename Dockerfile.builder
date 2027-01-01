FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS tools
WORKDIR /src
RUN apt-get update && apt-get install -y --no-install-recommends python3 curl unzip perl cmake make g++ && rustup target add wasm32-unknown-unknown
COPY scripts/verify.sh scripts/
RUN scripts/verify.sh --install-verus /opt/verus
ENV VERUS=/opt/verus/tools/verus
ADD --checksum=sha256:ab78fc657425500bc64f617e36bb6819c6b0d039c573642f603dd594b12fe0d3 https://raw.githubusercontent.com/verus-lang/verus/7c69201dc9760da87be2306d74fc2f281a4fbf50/LICENSE /licenses/verus
ADD --checksum=sha256:e617cad2ab9347e3129c2b171e87909332174e17961c5c3412d0799469111337 https://raw.githubusercontent.com/Z3Prover/z3/z3-4.16.0/LICENSE.txt /licenses/z3
COPY . .
ARG TARGETARCH
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=closed-builder-$TARGETARCH,target=/src/target \
    cargo test --release --locked -p contract-builder --lib && cargo test --release --locked -p closed-builder
ARG GUILD_COMMIT
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,id=closed-builder-$TARGETARCH,target=/src/target \
    cargo build --release --locked -p closed-builder && cp target/release/closed-builder /builder && \
    python3 scripts/licenses.py closed-builder "$(rustc -vV | sed -n 's/^host: //p')" >/licenses/program.txt && \
    cp "$(rustc --print sysroot)"/share/doc/rust/COPYRIGHT*.html /licenses && chmod 644 /licenses/*

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
LABEL org.opencontainers.image.title="Chrono Guild Builder" \
    org.opencontainers.image.source="https://github.com/ChronoAIProject/chrono-guild" \
    org.opencontainers.image.licenses="Apache-2.0"
RUN apt-get update && apt-get install -y --no-install-recommends python3 libstdc++6 && rm -rf /var/lib/apt/lists/* && \
    mkdir /home/author && echo 'author:x:56419:' >>/etc/group && \
    echo 'author:x:56419:56419::/home/author:/bin/false' >>/etc/passwd && \
    ln -s /usr/local/cargo /home/author/.cargo && ln -s /usr/local/rustup /home/author/.rustup && \
    ln -s /usr/local/cargo/bin/rustup /usr/bin/rustup && ln -s /opt/verus/tools/verus /usr/bin/verus
COPY --from=tools /usr/local/cargo/bin/rustup /usr/local/cargo/bin/rustup
COPY --from=tools /usr/local/rustup /usr/local/rustup
COPY --from=tools /opt/verus /opt/verus
RUN chmod -R go-w /usr/local /opt && chmod 755 /var/tmp /run/lock
COPY LICENSE /LICENSE
COPY --from=tools /licenses /licenses
COPY contracts/built-in /examples/built-in
COPY contracts/examples/supplier-invoice /examples/supplier-invoice
COPY contracts/builder/tests/reviewed /examples/reviewed
COPY contracts/builder/tests/small /examples/small
ADD --checksum=sha256:94f223db4431ebb797f97132f5504375e5e4a6f1447a9031824d19613d8b36a7 --chmod=444 https://raw.githubusercontent.com/ChronoAIProject/chrono-guild/036808cf174b41f4abf15453eff89d4a3b7cf94f/contracts/built-in/chrono-harness-engineering-v2/contract.rs /examples/v2/contract.rs
ADD --checksum=sha256:2f6697b9c48271a74feb124da4ed69cf823cfd5d8e17c8897113131ad40c7c0c --chmod=444 https://raw.githubusercontent.com/ChronoAIProject/chrono-guild/036808cf174b41f4abf15453eff89d4a3b7cf94f/contracts/built-in/chrono-harness-engineering-v2/outline.json /examples/v2/outline.json
RUN chmod 755 /examples/v2
COPY --from=tools /builder /builder
USER 56419:56419
EXPOSE 8443 9090
ENTRYPOINT ["/builder"]
CMD ["serve"]
