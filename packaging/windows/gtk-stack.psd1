# The GTK stack setup-build-env.ps1 builds with gvsbuild. CI keys its cache of
# the finished tree on this file's hash (.github/actions/windows-setup), so
# changing anything here rebuilds GTK once (about an hour).
@{
    # Pinned so that the cached tree and a fresh local build are the same.
    GvsbuildVersion = '2026.12.0'
    Projects        = @('gtk4', 'libadwaita', 'librsvg', 'adwaita-icon-theme', 'hicolor-icon-theme', 'gdk-pixbuf', 'dav1d', 'pango', 'pkgconf')
}
