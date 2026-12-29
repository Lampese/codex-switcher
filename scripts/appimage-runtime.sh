#!/usr/bin/env bash
# Run after linuxdeploy has collected GTK's libraries, before Tauri compresses
# and signs the image. Keep the bundled WebKit and its helper processes together.
set -euo pipefail

if [[ $1 == prepare ]]; then
  # Tauri reuses this plugin when present. Keep our pinned version in an
  # isolated cache so other Tauri projects retain their normal build settings.
  cache="${XDG_CACHE_HOME:?}/tauri"
  mkdir -p "$cache"
  upstream="$cache/gtk-upstream.sh"
  revision=dda522bce37387f1b853d9095713bfaa924c8423
  digest=7804c9eef13e59bf2783aad9882ef9db8f3f3f9e8d631874b1d348d550a3693f
  if [[ ! -f $upstream ]]; then
    curl --fail --location --retry 3 --silent --show-error \
      "https://raw.githubusercontent.com/tauri-apps/linuxdeploy-plugin-gtk/$revision/linuxdeploy-plugin-gtk.sh" \
      --output "$upstream.tmp"
    mv "$upstream.tmp" "$upstream"
  fi
  if [[ $(sha256sum "$upstream" | cut -d' ' -f1) != "$digest" ]]; then
    echo "GTK deployment plugin checksum mismatch" >&2
    exit 1
  fi
  plugin="$cache/linuxdeploy-plugin-gtk.sh"
  cat "$upstream" > "$plugin.tmp"
  printf '\nbash "$CODEX_SWITCHER_APPIMAGE_SCRIPT" clean "$APPDIR"\n' >> "$plugin.tmp"
  chmod 755 "$plugin.tmp"
  mv "$plugin.tmp" "$plugin"
  exit 0
fi

root=${2:?Expected an AppDir}
lib="$root/usr/lib"
hook="$root/apprun-hooks/linuxdeploy-plugin-gtk.sh"
[[ -d $lib && ! -L $lib && ! -L $root/usr && -f $hook && ! -L $hook ]] || {
  echo "Unexpected AppImage layout" >&2
  exit 1
}

# Host GVFS, Mesa and GStreamer plugins must load their matching system
# libraries. Mixing them with the build runner's versions breaks newer GNOME.
shopt -s nullglob
libraries=(
  "$lib"/lib{gio,glib,gmodule,gobject,gthread}-2.0.so*
  "$lib"/libwayland-{client,cursor,egl,server}.so*
  "$lib"/libgst*-1.0.so*
  "$lib"/lib{blkid,elf,ffi,mount,pcre2-8,selinux,zstd}.so*
)
case "$1" in
  clean)
    [[ ${root%/} == */"Codex Switcher.AppDir" && ! -L ${root%/} ]] || exit 1
    if (( ${#libraries[@]} )); then
      rm -- "${libraries[@]}"
    fi
    # Let GTK select the session backend and honor an explicit GDK_BACKEND.
    sed '/^export GDK_BACKEND=x11\([[:space:]].*\)\{0,1\}$/d' "$hook" > "$hook.tmp"
    mv "$hook.tmp" "$hook"
    ;;
  check)
    if (( ${#libraries[@]} )) || grep -q '^export GDK_BACKEND=' "$hook"; then
      echo "AppImage still overrides the host graphics or GLib runtime" >&2
      exit 1
    fi
    [[ -f $lib/libwebkit2gtk-4.1.so.0 && -f $root/AppRun ]]
    ;;
  *) exit 2 ;;
esac
