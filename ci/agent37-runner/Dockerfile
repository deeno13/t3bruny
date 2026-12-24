FROM ubuntu:24.04

ARG RUNNER_VERSION=2.339.1
ARG RUNNER_SHA256=54f810059f43463d2caf9d57fec2fc04fab8f57fd207c6d77be57ff7f07ba11f
ARG NODE_VERSION=22.15.1
ARG BUN_VERSION=1.2.12

ENV RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    BUN_INSTALL=/opt/bun \
    PATH=/opt/bun/bin:/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

RUN DEBIAN_FRONTEND=noninteractive apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      build-essential ca-certificates curl file git jq openssh-client pkg-config python3 rsync unzip xz-utils zstd \
      libayatana-appindicator3-dev librsvg2-dev libssl-dev libwebkit2gtk-4.1-dev libxdo-dev \
 && rm -rf /var/lib/apt/lists/* \
 && usermod -l node -d /home/node -m ubuntu \
 && groupmod -n node ubuntu \
 && mkdir -p /opt/actions-runner /opt/bun \
 && curl -fsSL -o /tmp/runner.tgz "https://github.com/actions/runner/releases/download/v${RUNNER_VERSION}/actions-runner-linux-x64-${RUNNER_VERSION}.tar.gz" \
 && echo "${RUNNER_SHA256}  /tmp/runner.tgz" | sha256sum -c - \
 && tar xzf /tmp/runner.tgz -C /opt/actions-runner && rm /tmp/runner.tgz \
 && /opt/actions-runner/bin/installdependencies.sh \
 && curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" \
    | tar -xJf - -C /usr/local --strip-components=1 \
 && curl -fsSL https://bun.sh/install | bash -s "bun-v${BUN_VERSION}" \
 && curl -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --component clippy,rustfmt --default-toolchain 1.98 \
 && chown -R node:node /opt/rustup /opt/cargo /opt/bun

COPY --chmod=0755 entrypoint.sh wake.py /usr/local/bin/

USER node
WORKDIR /home/node
EXPOSE 8080
ENTRYPOINT ["/bin/bash", "/usr/local/bin/entrypoint.sh"]
