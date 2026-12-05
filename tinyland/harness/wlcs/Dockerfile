FROM ghcr.io/joshuarli/musl-toolchain@sha256:38625d7a9d0fdba8721e580bea01247719f06aa121c6d126f449f68ba330b607 AS boost-headers
ARG TARGETARCH
RUN case "$TARGETARCH" in \
      amd64) sum=d098d009d70253832b6fd9edd9eb786b2fe8d09af5d5d753abef38537e7dba2f ;; \
      arm64) sum=28e3485844ad6952edafbffabbdf64efd54905ab98306f3d3d1d4512b6ec10de ;; \
      *) printf 'unsupported target architecture: %s\n' "$TARGETARCH" >&2; exit 1 ;; esac \
 && mkdir -p /tmp/boost /boost \
 && apk update \
 && apk fetch --output /tmp/boost boost1.84-dev \
 && echo "$sum  /tmp/boost/boost1.84-dev-1.84.0-r6.apk" | sha256sum -c - \
 && apk extract --destination /boost /tmp/boost/boost1.84-dev-1.84.0-r6.apk

FROM ghcr.io/joshuarli/musl-toolchain@sha256:38625d7a9d0fdba8721e580bea01247719f06aa121c6d126f449f68ba330b607
ADD --checksum=sha256:720a05ea4b6dbac75d19bb8fd9540e5083a429f0023aeb2bb08f19f97a1eb8dd https://mirror.17166969.xyz/current/alpine/keys/stuff-078fd572.rsa.pub /etc/apk/keys/stuff-078fd572.rsa.pub
COPY --from=oci.17166969.xyz/owned-tools@sha256:17b15658eaa48a259182d74f7b3cef5269a3f706f88a29ac07ce511db32ede1e /opt/laputa /opt/laputa
COPY --from=boost-headers /boost/usr/include/boost /usr/include/boost
ENV PATH=/opt/llvm-musl/bin:/opt/mold/bin:/root/.cargo/bin:/opt/laputa/bin:$PATH \
    CXX=/opt/llvm-musl/bin/clang++ \
    LDFLAGS=--unwindlib=libunwind \
    CARGO_NET_GIT_FETCH_WITH_CLI=false

ARG WLCS_COMMIT=2b385328366de5db19521b9b3eef81861430d984

RUN apk add --no-cache --repository=https://mirror.17166969.xyz/current/alpine/v3.24/main --repository=https://mirror.17166969.xyz/current/alpine/v3.24/community pkgconf=2.5.1-r0 \
        wayland-dev=1.25.0-r0 wayland-protocols=1.48-r0

# Alpine's gtest is built against libstdc++; build it against the owned clang++'s libc++.
ARG GOOGLETEST_VERSION=1.17.0
RUN curl -fsSL "https://github.com/google/googletest/releases/download/v$GOOGLETEST_VERSION/googletest-$GOOGLETEST_VERSION.tar.gz" -o /tmp/googletest.tar.gz \
 && echo "65fab701d9829d38cb77c14acdc431d2108bfdbf8979e40eb8ae567edf10b27c  /tmp/googletest.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/googletest.tar.gz -C /tmp \
 && cmake -G Ninja -S "/tmp/googletest-$GOOGLETEST_VERSION" -B /tmp/googletest-build -DCMAKE_BUILD_TYPE=Release \
 && cmake --build /tmp/googletest-build --target install --parallel 2 \
 && rm -rf /tmp/googletest.tar.gz "/tmp/googletest-$GOOGLETEST_VERSION" /tmp/googletest-build

COPY ack-initial-configure.patch /ack-initial-configure.patch
ADD --checksum=sha256:0b71d482a6cf467b96fe05b4e14bbb600eb2ef30ec130f672069c5d37b854ecc https://codeload.github.com/canonical/wlcs/tar.gz/${WLCS_COMMIT} /wlcs.tar.gz
RUN mkdir /wlcs-src \
 && tar -xzf /wlcs.tar.gz -C /wlcs-src --strip-components=1 \
 && git -C /wlcs-src apply /ack-initial-configure.patch \
 && cmake -G Ninja -S /wlcs-src -B /wlcs-build -DCMAKE_BUILD_TYPE=Debug \
 && cmake --build /wlcs-build --target wlcs --parallel 2 \
 && rm /wlcs.tar.gz

RUN set -eu; arch="$(uname -m)"; case "$arch" in \
      aarch64) kache_sum=b393dc01b8bb3c30d2dec3796cdb932b64fb1356f66db5b84530af95995d4b41; engine_sum=8caef4f5bd9a3a3bb3b87ca3d9fb4ac2eeecfa426df78b7c98aea56c808f41fa ;; \
      x86_64) kache_sum=64c402c579de9648b766ff262745a7454a828b3a57627daf8a3e8ed2380f79a1; engine_sum=124fa8529d6b55c6aa7a4a6d91a89fcc09a83e57fd0a3cdfb864397c3671aa83 ;; \
      *) printf 'unsupported host architecture: %s\n' "$arch" >&2; exit 1 ;; esac; \
    for name in kache kache-engine; do \
      asset="$name-$arch-unknown-linux-musl-static.zip"; \
      curl -fsSL "https://github.com/joshuarli/kache/releases/download/release-2343033e183f5b0d72f4c023400cbdbc099a8450/$asset" -o "/tmp/$asset" || exit; \
      case "$name" in kache) sum="$kache_sum" ;; *) sum="$engine_sum" ;; esac; \
      echo "$sum  /tmp/$asset" | sha256sum -c || exit; \
      unzip -p "/tmp/$asset" "$name-$arch-unknown-linux-musl-static" > "/usr/local/bin/$name" || exit; \
      chmod +x "/usr/local/bin/$name"; rm "/tmp/$asset"; \
    done
ENV RUSTC_WRAPPER=/usr/local/bin/kache RUSTFLAGS="-Ctarget-feature=-crt-static"

WORKDIR /src
