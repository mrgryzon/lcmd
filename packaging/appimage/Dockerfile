FROM debian:13

ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    RUSTUP_TOOLCHAIN=1.95.0 \
    LCMD_APPIMAGE_IN_CONTAINER=1 \
    PATH=/opt/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

# deb-src lists come from the same update as the installed packages, so that
# download-sources.sh can fetch the exact sources of what the AppImage bundles.
RUN sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        build-essential \
        ca-certificates \
        curl \
        dbus-daemon \
        dconf-gsettings-backend \
        file \
        findutils \
        gettext \
        glib-networking \
        gvfs \
        libadwaita-1-dev \
        libbz2-dev \
        libdav1d-dev \
        libgdk-pixbuf-2.0-dev \
        libgirepository1.0-dev \
        libgtk-4-dev \
        liblzma-dev \
        libvte-2.91-gtk4-dev \
        lintian \
        librsvg2-dev \
        librsvg2-bin \
        patchelf \
        pkg-config \
        xauth \
        xvfb

RUN test "$(pkg-config --modversion gtk4 | cut -d. -f1-2)" = "4.18" \
    && test "$(pkg-config --modversion libadwaita-1 | cut -d. -f1-2)" = "1.7"

RUN curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
        | sh -s -- -y --no-modify-path --default-toolchain 1.95.0 --profile minimal \
    && rustup toolchain install 1.95.0 --profile minimal

RUN install -d -m 1777 /work /cargo-home /cargo-target /output \
    && curl --proto '=https' --tlsv1.2 -fsSL \
        https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-x86_64.AppImage \
        -o /usr/local/bin/linuxdeploy-x86_64.AppImage \
    && echo "c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d  /usr/local/bin/linuxdeploy-x86_64.AppImage" \
        | sha256sum --check --status \
    && chmod 0755 /usr/local/bin/linuxdeploy-x86_64.AppImage \
    && curl --proto '=https' --tlsv1.2 -fsSL \
        https://raw.githubusercontent.com/linuxdeploy/linuxdeploy-plugin-gtk/7a3fbc31a9e5075073ff8790f26effbac5f84453/linuxdeploy-plugin-gtk.sh \
        -o /usr/local/bin/linuxdeploy-plugin-gtk \
    && echo "b0f4cbc684a0103a9651f0955b635eaea0096b3a66c0f5a2c2aa337960375171  /usr/local/bin/linuxdeploy-plugin-gtk" \
        | sha256sum --check --status \
    && chmod 0755 /usr/local/bin/linuxdeploy-plugin-gtk \
    && curl --proto '=https' --tlsv1.2 -fsSL \
        https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage \
        -o /usr/local/bin/appimagetool-x86_64.AppImage \
    && echo "e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03  /usr/local/bin/appimagetool-x86_64.AppImage" \
        | sha256sum --check --status \
    && chmod 0755 /usr/local/bin/appimagetool-x86_64.AppImage

COPY build-in-container.sh /usr/local/bin/build-in-container
RUN chmod 0755 /usr/local/bin/build-in-container

WORKDIR /work
ENTRYPOINT ["/usr/local/bin/build-in-container"]
