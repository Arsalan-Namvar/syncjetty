# Build the checked-out source: makepkg -si from the repository root.
pkgname=syncjetty
pkgver=0.1.0
pkgrel=4
pkgdesc='Google Drive streaming client with graphical settings and terminal controls'
arch=('x86_64')
url='https://github.com/Arsalan-Namvar/syncjetty'
license=('MIT')
depends=('glibc' 'gcc-libs' 'glib2' 'fuse3' 'libsecret' 'xdg-utils' 'nss' 'nspr'
         'at-spi2-core' 'libcups' 'libdrm' 'dbus' 'libxcb' 'libxkbcommon'
         'libx11' 'libxcomposite' 'libxdamage' 'libxext' 'libxfixes' 'libxrandr'
         'mesa' 'alsa-lib' 'pango' 'cairo' 'gtk3' 'systemd')
makedepends=('rust>=1.100.0' 'nodejs>=26.14.0' 'pnpm>=12.27.0' 'pkgconf' 'git' 'python')
optdepends=('gnome-keyring: Secret Service credential storage'
            'kwallet: alternative Secret Service credential storage'
            'xdg-desktop-portal: system appearance detection')
conflicts=('syncjetty-private')
# Rust's lld cannot link GCC LTO objects from bundled SQLite and ring.
options=('!strip' '!debug' '!lto')
source=()
sha256sums=()

# makepkg must never use our Rust src/, including when BUILDDIR is the clone's parent.
if [[ $BUILDDIR -ef $startdir || $BUILDDIR/$pkgname -ef $startdir ]]; then
    BUILDDIR="$startdir/target/makepkg"
fi

build() {
    cd "$startdir"
    CARGO_TARGET_DIR="$srcdir/engine" python packaging/build-engine.py || return
    pnpm --dir graphical install --frozen-lockfile
    SYNCJETTY_GRAPHICAL_OUTPUT="$srcdir/graphical" pnpm --dir graphical package
}

package() {
    # Repackaging replaces only our generated staging directory, never user state.
    rm -rf -- "$srcdir/root"
    sh "$startdir/packaging/stage.sh" "$srcdir/root" \
        "$srcdir/engine/release/syncjetty" "$srcdir/graphical/syncjetty-workspace-linux-x64"
    cp -a "$srcdir/root/." "$pkgdir/"
    install -Dm644 "$startdir/packaging/syncjetty.service" \
        "$pkgdir/usr/lib/systemd/user/syncjetty.service"
}
