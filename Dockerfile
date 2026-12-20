# The Rust version must match rust-toolchain.toml. See the reason there.
FROM rust:1.100.1-alpine3.24@sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915 AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
# Thin LTO and more codegen units build much faster. The binary is a bit larger, which only
# matters for the Remote build.
ENV CARGO_PROFILE_RELEASE_LTO=thin \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
# Build the dependencies first. A local build caches this layer until Cargo.toml, Cargo.lock, the
# build script or the Rust version change. The empty main uses no dependency, so Cargo would warn
# about each one: this step allows that lint. The copy of all files below restores Cargo.toml.
COPY Cargo.toml Cargo.lock build.rs build_version.rs rust-toolchain.toml ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && \
    printf '\n[lints.cargo]\nunused_dependencies = "allow"\n' >> Cargo.toml && \
    cargo build --release --locked
COPY . .
# The image has no git data: the release build gives the version and the date. The arguments
# come after the dependency layer, so a new value does not rebuild the dependencies.
ARG UC_VERSION
ARG UC_RELEASE_DATE
# The copied files can be older than the build output of the step above.
RUN touch src/main.rs && \
    cargo build --release --locked && \
    cp target/release/uc-intg-appletv /uc-intg-appletv
RUN mkdir /data

FROM scratch
USER 65532:65532
COPY --from=build /uc-intg-appletv /uc-intg-appletv
COPY --from=build --chown=65532:65532 /data /data
COPY LICENSE THIRD-PARTY-LICENSES.md /licenses/
ENV UC_CONFIG_HOME=/data
VOLUME /data
# The WebSocket port. It also serves the artwork.
EXPOSE 9090
ENTRYPOINT ["/uc-intg-appletv"]
