# The builder of `cargo xtask dist-plugins`: the Debian 13 builder of the other Linux
# packages (its glibc), plus the compilers for the Windows programs that run plugins
# for Windows through Wine. Built by packaging/appimage/build-appimage.sh plugins.
FROM io.github.mrgryzon.lcmd/appimage-builder:local

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        gcc-mingw-w64-x86-64 gcc-mingw-w64-i686 \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add x86_64-pc-windows-gnu i686-pc-windows-gnu \
    && chmod -R a+rX /opt/rustup
