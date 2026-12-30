# --- Stage 1: Compile Niri from source ---
FROM mcr.microsoft.com/devcontainers/base:debian AS niri-builder

RUN apt-get update && export DEBIAN_FRONTEND=noninteractive \
    && apt-get install -y --no-install-recommends \
        build-essential \
        clang \
        curl \
        git \
        pkg-config \
        libudev-dev \
        libgbm-dev \
        libxkbcommon-dev \
        libegl1-mesa-dev \
        libwayland-dev \
        libinput-dev \
        libdbus-1-dev \
        libsystemd-dev \
        libseat-dev \
        libpipewire-0.3-dev \
        libpango1.0-dev \
        libdisplay-info-dev \
    && rm -rf /var/lib/apt/lists/*

# Install Rust temporarily just to compile Niri
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"

# Clone and build Niri
RUN git clone --depth 1 --branch v26.04 "https://github.com/niri-wm/niri" /tmp/niri \
    && cd /tmp/niri \
    && cargo build --release --locked \
    && strip target/release/niri

# --- Stage 2: Final Dev Container Image ---
FROM mcr.microsoft.com/devcontainers/base:debian

# Install runtime & dev libraries for GTK4, Xvfb, GNOME, KDE, and Niri
RUN apt-get update && export DEBIAN_FRONTEND=noninteractive \
    && apt-get install -y --no-install-recommends \
        build-essential \
        pkg-config \
        libgtk-4-dev \
        libadwaita-1-dev \
        gvfs-backends \
        xvfb \
        xauth \
        dbus-x11 \
        weston \
        gnome-shell \
        kwin-wayland \
        # Niri runtime shared libraries
        libudev1 \
        libgbm1 \
        libxkbcommon0 \
        libegl1 \
        libwayland-server0 \
        libinput10 \
        libdbus-1-3 \
        libsystemd0 \
        libseat1 \
        libpipewire-0.3-0 \
        libpango-1.0-0 \
        libpangocairo-1.0-0 \
        libdisplay-info2 \
        xwayland \
        # Headless Wayland compositor, screen capture and input tools
        labwc \
        grim \
        slurp \
        wl-clipboard \
        wtype \
        foot \
        dbus-daemon \
        fonts-dejavu-core \
        adwaita-icon-theme \
        libgl1-mesa-dri \
        mesa-utils \
    && apt-get clean && rm -rf /var/lib/apt/lists/*

# Extra tools: scripting and search, plus what lcmd needs to build, check and test
# (see .github/workflows/ci.yml). unrar is only in Debian's non-free component.
# Packages already installed above are not repeated.
RUN sed -i 's/^Components: main$/Components: main non-free/' /etc/apt/sources.list.d/debian.sources \
    && apt-get update && export DEBIAN_FRONTEND=noninteractive \
    && apt-get install -y --no-install-recommends \
        # Core tools, Python
        ca-certificates \
        curl \
        wget \
        git \
        python3 \
        python3-pip \
        python3-venv \
        ripgrep \
        jq \
        procps \
        # Workflow linting (actionlint runs shellcheck on run: scripts)
        shellcheck \
        # Build and UI generation
        libvte-2.91-gtk4-dev \
        libdav1d-dev \
        blueprint-compiler \
        # GUI tests and X11 smoke scripts
        python3-gi \
        python3-pil \
        gir1.2-gtk-4.0 \
        gir1.2-adw-1 \
        libxtst6 \
        gstreamer1.0-plugins-base \
        gstreamer1.0-plugins-good \
        glycin-loaders \
        imagemagick \
        shared-mime-info \
        gvfs \
        xdg-utils \
        # Archive tools
        zip \
        unzip \
        unrar \
        7zip \
        libarchive-tools \
        zstd \
        # Disk images: making the committed test fixtures of the disk image
        # readers and checking what lcmd writes into images (the tests
        # themselves do not need these)
        qemu-utils \
        e2fsprogs \
        ntfs-3g \
        exfatprogs \
        btrfs-progs \
        squashfs-tools \
        xfsprogs \
        cryptsetup-bin \
        dislocker \
        python3-cryptography \
        dosfstools \
        mtools \
        # LVM2 (docs/DISK_IMAGES.md, "Tools for fixtures"): pvck reads the
        # labels and metadata of synthetic images (lvm_make.py), thin_check
        # and thin_dump check thin pool metadata; making real volumes needs
        # root and device-mapper, which the container does not have
        lvm2 \
        thin-provisioning-tools \
        # setfattr/getfattr: extended attributes in the ext and Btrfs fixtures
        attr \
        # Desktop entry and AppStream validation
        appstream \
        desktop-file-utils \
    && apt-get clean && rm -rf /var/lib/apt/lists/*

# Desktop programs lcmd starts or follows, to check them inside the container:
# the terminal emulators with their own launch flags in
# lcmd-app/src/terminal/external_terminal.rs (running executables with Enter, "Open
# terminal here"), icon themes for the icon theme settings, the .deb checks of
# packaging/linux/stage-deb.sh (lintian), and a debugger.
RUN apt-get update && export DEBIAN_FRONTEND=noninteractive \
    && apt-get install -y --no-install-recommends \
        # Terminal emulators
        ptyxis \
        gnome-console \
        gnome-terminal \
        konsole \
        xfce4-terminal \
        mate-terminal \
        xterm \
        kitty \
        alacritty \
        # Icon themes
        papirus-icon-theme \
        breeze-icon-theme \
        # .deb packaging checks
        dpkg-dev \
        lintian \
        # Debugging
        gdb \
    && apt-get clean && rm -rf /var/lib/apt/lists/*

# cargo-deny (dependency and licence checks), prebuilt and checksum-verified
ARG CARGO_DENY_VERSION=0.22.3
RUN cd /tmp \
    && name="cargo-deny-${CARGO_DENY_VERSION}-$(uname -m)-unknown-linux-musl" \
    && url="https://github.com/EmbarkStudios/cargo-deny/releases/download/${CARGO_DENY_VERSION}/${name}.tar.gz" \
    && curl -sSfLO "$url" \
    && echo "$(curl -sSfL "$url.sha256")  ${name}.tar.gz" | sha256sum -c - \
    && tar -xzf "${name}.tar.gz" \
    && install -m 755 "${name}/cargo-deny" /usr/local/bin/cargo-deny \
    && rm -rf "${name}" "${name}.tar.gz"

# actionlint (GitHub Actions workflow linter), prebuilt; the release is pinned
# and verified against the sha256 values from its actionlint_<version>_checksums.txt.
ARG ACTIONLINT_VERSION=1.7.12
ARG ACTIONLINT_SHA256_AMD64=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
ARG ACTIONLINT_SHA256_ARM64=325e971b6ba9bfa504672e29be93c24981eeb1c07576d730e9f7c8805afff0c6
RUN cd /tmp \
    && case "$(uname -m)" in \
        x86_64) arch=amd64; sum="$ACTIONLINT_SHA256_AMD64" ;; \
        aarch64) arch=arm64; sum="$ACTIONLINT_SHA256_ARM64" ;; \
        *) echo "actionlint: unsupported architecture $(uname -m)" >&2; exit 1 ;; \
    esac \
    && name="actionlint_${ACTIONLINT_VERSION}_linux_${arch}.tar.gz" \
    && curl -sSfLO "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/${name}" \
    && echo "${sum}  ${name}" | sha256sum -c - \
    && tar -xzf "${name}" actionlint \
    && install -m 755 actionlint /usr/local/bin/actionlint \
    && rm -f actionlint "${name}"

# Copy the compiled Niri binary and default config from Stage 1
COPY --from=niri-builder /tmp/niri/target/release/niri /usr/local/bin/niri
COPY --from=niri-builder /tmp/niri/resources/default-config.kdl /etc/niri/config.kdl
