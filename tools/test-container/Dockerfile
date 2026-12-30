# Headless test environment for lcmd: current GTK4, libadwaita and VTE on
# Arch Linux, Xvfb, a D-Bus session, the archive tools the tests use and
# OpenSSH (a throwaway sshd and ssh-agent for the SFTP tests) and vsftpd (the
# same for the FTP tests; Arch has no package of ProFTPD, the other server of
# those tests: it is in Dockerfile.minimum) and Dovecot (a throwaway server for
# the tests of the IMAP sample plugin), Pillow (the picture sample), and zsh
# and fish (the shell integration).
# Built and used by tools/test-in-container.sh; the test binaries are built on
# the host and mounted in, so the image has no Rust toolchain.
FROM archlinux:latest

ENV LANG=C.UTF-8

RUN pacman -Syu --noconfirm --needed \
        gtk4 libadwaita vte4 dav1d python python-gobject python-pillow \
        gst-plugins-base gst-plugins-good glycin imagemagick \
        xorg-server-xvfb xorg-xauth libxtst dbus \
        adwaita-icon-theme ttf-dejavu shared-mime-info gvfs xdg-utils \
        zip unzip unrar 7zip libarchive git e2fsprogs openssh vsftpd dovecot zsh fish \
    && pacman -Scc --noconfirm

# One real (non-C) locale: gettext ignores LANGUAGE in the C locale, and the
# translation tests (i18n_tests) need to select a language.
RUN echo 'en_US.UTF-8 UTF-8' >> /etc/locale.gen && locale-gen

ENV GDK_BACKEND=x11 GTK_A11Y=none GSK_RENDERER=cairo NO_AT_BRIDGE=1
