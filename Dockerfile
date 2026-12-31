# syntax=docker/dockerfile:1
# The service for production. It is built without the mock and its development sign-in.
FROM --platform=$BUILDPLATFORM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build
ENV RUSTUP_TOOLCHAIN=1.100.1 \
	CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
RUN apt-get update \
	&& apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross python3 \
	&& rustup target add x86_64-unknown-linux-gnu
WORKDIR /src
# Keep compiled dependencies in a layer that BuildKit can export to the CI cache.
COPY --parents Cargo.toml Cargo.lock crates/*/Cargo.toml scripts/licenses.py ./
ENV CARGO_BUILD_TARGET=x86_64-unknown-linux-gnu
RUN set -eu; \
	for crate in crates/*; do mkdir "$crate/src"; touch "$crate/src/lib.rs"; done; \
	mkdir -p crates/guild-contract/src/bin crates/guild-contract/tests; \
	touch crates/guild-contract/src/bin/spec.rs crates/guild-contract/tests/contract.rs crates/guild-service/src/main.rs; \
	mkdir /licenses; \
	python3 scripts/licenses.py guild-service $CARGO_BUILD_TARGET --no-default-features >/licenses/program.txt; \
	cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" /licenses/rust-library.html; \
	cargo build --release --locked -p guild-service --no-default-features --lib; \
	cargo clean --release -p guild-service -p guild-contract -p guild-contract-kit -p program-engine -p guild-rules -p guild-valkey; \
	rm -rf crates
COPY crates crates
COPY contracts contracts
ARG GUILD_COMMIT=unknown
RUN cargo build --release --locked -p guild-service --no-default-features \
	&& cp target/x86_64-unknown-linux-gnu/release/guild /guild

# The web board. Its files are the same on every platform.
FROM --platform=$BUILDPLATFORM node:22-bookworm-slim@sha256:c88745c2d38bc82ba20d2bdfdb18423b1d2b8968dbcfc6dbae140044ed14b31e AS board
WORKDIR /src/web
COPY web/package.json web/package-lock.json web/.npmrc ./
RUN npm ci --no-audit --no-fund
COPY spec/openapi.json /src/spec/openapi.json
COPY web ./
RUN npm run build

FROM --platform=linux/amd64 gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
LABEL org.opencontainers.image.title="Chrono Guild" \
	org.opencontainers.image.source="https://github.com/ChronoAIProject/chrono-guild" \
	org.opencontainers.image.licenses="Apache-2.0"
COPY --from=build /guild /guild
COPY --from=board /src/web/dist /board
COPY LICENSE /LICENSE
COPY --from=build /licenses /licenses
ENV GUILD_BOARD_FILES=/board
USER 65532:65532
EXPOSE 8080 9090
ENTRYPOINT ["/guild"]
CMD ["serve"]
