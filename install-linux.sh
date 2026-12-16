#!/usr/bin/env bash
# install-linux.sh — Install screen-ruler binary, desktop entry, icon, and keyboard shortcut.
#
# Usage:
#   ./install-linux.sh [-d INSTALL_DIR] [-b BINARY]
#
# The binary is taken from next to this script (as in a release archive), else
# from target/release/screen-ruler (after `cargo build --release`), or from -b.
# The icon, screen-ruler.svg, is taken from next to this script, else from
# crates/ruler-app/assets/.
# It copies the binary into INSTALL_DIR (default: current directory), installs a
# .desktop file and its icon, and registers a global Super+Shift+R shortcut for
# the detected desktop environment (GNOME, KDE Plasma, Hyprland, Sway).
# On GNOME it also allows Screen Ruler, when started from the application list,
# to take screenshots without the portal's permission prompt, which GNOME cannot
# show to an app with no window (see "Allow screenshots on GNOME" below).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
INSTALL_DIR="$PWD"
BINARY=""
APP_NAME="Screen Ruler"
# Must equal the app id set in crates/ruler-app/src/main.rs, which ties the open window to $APP_ID.desktop.
APP_ID="screen-ruler"
SHORTCUT_DISPLAY="Super+Shift+R"

usage() {
    echo "Usage: $0 [-d INSTALL_DIR] [-b BINARY]"
    echo
    echo "  -d DIR   Install the binary into DIR (default: current directory)"
    echo "  -b FILE  Install FILE (default: the screen-ruler binary next to this"
    echo "           script, else target/release/screen-ruler)"
    echo "  -h       Show this help"
    exit 0
}

while getopts "d:b:h" opt; do
    case "$opt" in
        d) INSTALL_DIR="$OPTARG" ;;
        b) BINARY="$OPTARG" ;;
        h) usage ;;
        *) usage ;;
    esac
done

# --- Locate the built binary ------------------------------------------------

if [[ -z "$BINARY" ]]; then
    for candidate in "$SCRIPT_DIR/screen-ruler" "$SCRIPT_DIR/target/release/screen-ruler"; do
        if [[ -f "$candidate" ]]; then BINARY="$candidate"; break; fi
    done
fi
if [[ -z "$BINARY" || ! -f "$BINARY" ]]; then
    echo "Error: screen-ruler binary not found${BINARY:+ at $BINARY}."
    echo "Build it first:  cargo build --release   (or pass -b /path/to/screen-ruler)"
    exit 1
fi

# --- Copy binary to install dir ---------------------------------------------

mkdir -p "$INSTALL_DIR"
INSTALL_DIR="$(cd "$INSTALL_DIR" && pwd)"   # resolve to absolute path
EXEC_PATH="$INSTALL_DIR/$APP_ID"

# Portable realpath fallback for systems without coreutils realpath.
resolve_path() { cd "$(dirname "$1")" && echo "$PWD/$(basename "$1")"; }

if [[ "$EXEC_PATH" != "$(resolve_path "$BINARY")" ]]; then
    cp "$BINARY" "$EXEC_PATH"
    echo "Installed binary → $EXEC_PATH"
else
    echo "Binary already at $EXEC_PATH"
fi
chmod +x "$EXEC_PATH"

# --- Detect desktop environment ---------------------------------------------

detect_de() {
    local de="${XDG_CURRENT_DESKTOP:-}"
    de="${de,,}"  # lowercase
    case "$de" in
        *gnome*)    echo "gnome"    ;;
        *kde*)      echo "kde"      ;;
        *hyprland*) echo "hyprland" ;;
        *sway*)     echo "sway"     ;;
        *)
            # Fallback: check running processes.
            if pgrep -x gnome-shell  &>/dev/null; then echo "gnome"
            elif pgrep -x plasmashell &>/dev/null; then echo "kde"
            elif pgrep -x Hyprland   &>/dev/null; then echo "hyprland"
            elif pgrep -x sway       &>/dev/null; then echo "sway"
            else echo "unknown"
            fi
            ;;
    esac
}

DE="$(detect_de)"
echo "Detected desktop environment: $DE"

# --- Install icon -----------------------------------------------------------

ICON=""
for candidate in "$SCRIPT_DIR/$APP_ID.svg" "$SCRIPT_DIR/crates/ruler-app/assets/$APP_ID.svg"; do
    if [[ -f "$candidate" ]]; then ICON="$candidate"; break; fi
done

ICON_THEME_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
ICON_DIR="$ICON_THEME_DIR/scalable/apps"
# Without the icon, still install: a generic icon beats no launcher entry.
DESKTOP_ICON="utilities-terminal"
if [[ -z "$ICON" ]]; then
    echo "Icon $APP_ID.svg not found next to this script; the desktop entry uses a generic icon."
elif mkdir -p "$ICON_DIR" && cp "$ICON" "$ICON_DIR/$APP_ID.svg"; then
    DESKTOP_ICON="$APP_ID"
    echo "Installed icon → $ICON_DIR/$APP_ID.svg"

    # A stale icon cache hides a new icon; refresh it only where one exists.
    if [[ -f "$ICON_THEME_DIR/icon-theme.cache" ]] && command -v gtk-update-icon-cache &>/dev/null; then
        gtk-update-icon-cache -q -t "$ICON_THEME_DIR" 2>/dev/null || true
    fi
else
    echo "Could not install the icon into $ICON_DIR; the desktop entry uses a generic icon."
fi

# --- Install .desktop file --------------------------------------------------

DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$DESKTOP_DIR"
DESKTOP_FILE="$DESKTOP_DIR/$APP_ID.desktop"

# Write the path as one Exec argument, per the Desktop Entry spec. It is always
# quoted, which is simpler than deciding when it must be. Inside the quotes, \,
# ", ` and $ take a backslash (\ first, so the others' backslashes are not
# doubled), and % is doubled so it is not read as a field code. The Exec value
# is then a key-file string, which doubles every backslash once more.
DESKTOP_EXEC="${EXEC_PATH//\\/\\\\}"
DESKTOP_EXEC="${DESKTOP_EXEC//\"/\\\"}"
DESKTOP_EXEC="${DESKTOP_EXEC//\`/\\\`}"
DESKTOP_EXEC="${DESKTOP_EXEC//\$/\\\$}"
DESKTOP_EXEC="${DESKTOP_EXEC//%/%%}"
DESKTOP_EXEC="\"$DESKTOP_EXEC\""
DESKTOP_EXEC="${DESKTOP_EXEC//\\/\\\\}"

# Started from the application list, Screen Ruler waits this long before its
# screenshot: otherwise the launcher's closing animation would be in it. Keyboard
# shortcuts have no such animation and start it without a delay. Not on KDE
# Plasma: its global shortcut starts this desktop entry itself, so a delay here
# would slow the shortcut too.
LAUNCHER_DELAY_MS=300
DESKTOP_ENTRY_EXEC="$DESKTOP_EXEC --delay $LAUNCHER_DELAY_MS"
if [[ "$DE" == kde ]]; then
    DESKTOP_ENTRY_EXEC="$DESKTOP_EXEC"
fi

cat > "$DESKTOP_FILE" <<EOF
[Desktop Entry]
Type=Application
Name=$APP_NAME
Comment=Measure on-screen UI elements using edge detection
Exec=$DESKTOP_ENTRY_EXEC
Icon=$DESKTOP_ICON
Terminal=false
Categories=Utility;
Keywords=ruler;measure;pixel;screen;
EOF

echo "Installed desktop entry → $DESKTOP_FILE"
# GLib looks for the program before it undoes the doubled %, and finds none.
if [[ "$EXEC_PATH" == *%* ]]; then
    echo "The install path contains '%': some desktops, GNOME among them, cannot read such an entry and will not list $APP_NAME. The keyboard shortcut is not affected."
fi

# Update the MIME-type database (not required for launcher visibility, but
# harmless and expected by some desktop environments).
if command -v update-desktop-database &>/dev/null; then
    update-desktop-database "$DESKTOP_DIR" 2>/dev/null || true
fi

# --- Allow screenshots on GNOME ---------------------------------------------

# Started from the application list, Screen Ruler is known to the desktop portal
# by its desktop entry, and the portal asks GNOME to show a permission prompt for
# the screenshot. GNOME shows that prompt only for the focused app, and Screen
# Ruler has no window before its first screenshot, so the prompt is refused and
# Screen Ruler quits at once. Recording the permission here avoids the prompt.
# Started from the keyboard shortcut or a terminal, Screen Ruler is not tied to
# the desktop entry and GNOME allows the prompt, so those do not need it.
PERMISSION_STORE="org.freedesktop.impl.portal.PermissionStore"
PERMISSION_STORE_PATH="/org/freedesktop/impl/portal/PermissionStore"

# Calls a method of the portal permission store: permission_store METHOD ARGS...
permission_store() {
    local method="$1"; shift
    gdbus call --session --dest "$PERMISSION_STORE" --object-path "$PERMISSION_STORE_PATH" \
        --method "$PERMISSION_STORE.$method" "$@"
}

# Prints the command that records "yes" by hand.
print_allow_command() {
    echo "To allow it later, run:"
    echo "  gdbus call --session --dest $PERMISSION_STORE --object-path $PERMISSION_STORE_PATH --method $PERMISSION_STORE.SetPermission screenshot true screenshot $APP_ID \"['yes']\""
}

# Records "yes" unless an answer is already stored: a "no" is the user's choice
# and is kept. Returns 1 only when the permission could not be recorded.
allow_gnome_screenshot() {
    if ! command -v gdbus &>/dev/null; then
        echo "gdbus not found."
        return 1
    fi

    # The table does not exist before its first answer: an error means "not set".
    local stored
    stored="$(permission_store GetPermission screenshot screenshot "$APP_ID" 2>/dev/null)" || stored=""
    case "$stored" in
        *"'no'"*)
            echo "The screenshot permission for $APP_NAME is set to \"no\" and was left as is: launching it from the application list will fail until it is allowed."
            print_allow_command
            ;;
        *"'yes'"*)
            echo "$APP_NAME, when started from the application list, is already allowed to take screenshots without the GNOME permission prompt."
            ;;
        *)
            permission_store SetPermission screenshot true screenshot "$APP_ID" "['yes']" >/dev/null || return 1
            echo "Allowed $APP_NAME, when started from the application list, to take screenshots without the GNOME permission prompt."
            ;;
    esac
}

if [[ "$DE" == gnome ]] && ! allow_gnome_screenshot; then
    echo "Could not allow $APP_NAME, when started from the application list, to take screenshots without the GNOME permission prompt."
    echo "Launching it from the application list may fail; launching it with the keyboard shortcut is not affected."
    print_allow_command
fi

# --- Shortcut helpers per DE ------------------------------------------------

install_gnome_shortcut() {
    local binding="<Super><Shift>r"
    local schema="org.gnome.settings-daemon.plugins.media-keys"
    local path_prefix="/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings"

    if ! command -v gsettings &>/dev/null \
        || ! gsettings list-schemas 2>/dev/null | grep -q "^${schema}$"; then
        echo "gsettings or GNOME media-keys schema not available; skipping shortcut."
        return 1
    fi

    # Read the current list of custom-keybinding slots.
    local current
    current="$(gsettings get "$schema" custom-keybindings)" || return 1

    # Check if screen-ruler is already registered in any slot.
    local slots
    slots="$(echo "$current" | tr -d "[]' " | tr ',' '\n')"
    for slot in $slots; do
        if [[ -z "$slot" ]]; then continue; fi
        local cmd
        cmd="$(gsettings get "$schema.custom-keybinding:$slot" command 2>/dev/null || true)"
        if [[ "$cmd" == *"$APP_ID"* ]]; then
            gsettings set "$schema.custom-keybinding:$slot" name    "'$APP_NAME'"       || return 1
            gsettings set "$schema.custom-keybinding:$slot" command "'\"$EXEC_PATH\"'" || return 1
            gsettings set "$schema.custom-keybinding:$slot" binding "'$binding'"        || return 1
            echo "Updated existing GNOME shortcut (${slot}) → $SHORTCUT_DISPLAY"
            return
        fi
    done

    # Find the next unused slot index.
    # Use a leading slash in the pattern so "custom1/" never matches "custom10/".
    local idx=0
    while echo "$current" | grep -qF "/custom${idx}/"; do
        idx=$((idx + 1))
    done
    local new_slot="$path_prefix/custom${idx}/"

    if [[ "$current" == "@as []" ]]; then
        gsettings set "$schema" custom-keybindings "['$new_slot']" || return 1
    else
        local updated
        updated="$(echo "$current" | sed "s|]$|, '$new_slot']|")"
        gsettings set "$schema" custom-keybindings "$updated" || return 1
    fi

    gsettings set "$schema.custom-keybinding:$new_slot" name "'$APP_NAME'" || return 1
    gsettings set "$schema.custom-keybinding:$new_slot" command "'\"$EXEC_PATH\"'" || return 1
    gsettings set "$schema.custom-keybinding:$new_slot" binding "'$binding'" || return 1

    echo "Registered GNOME shortcut ($new_slot) → $SHORTCUT_DISPLAY"
}

install_kde_shortcut() {
    local kwrite=""
    if   command -v kwriteconfig6 &>/dev/null; then kwrite="kwriteconfig6"
    elif command -v kwriteconfig5 &>/dev/null; then kwrite="kwriteconfig5"
    fi

    if [[ -z "$kwrite" ]]; then
        echo "kwriteconfig not found; cannot register KDE shortcut automatically."
        return 1
    fi

    local config_file="kglobalshortcutsrc"
    local group="$APP_ID.desktop"
    local binding="Meta+Shift+R"

    # Write the shortcut entry.
    "$kwrite" --file "$config_file" --group "$group" \
        --key "_k_friendly_name" "$APP_NAME" || return 1
    "$kwrite" --file "$config_file" --group "$group" \
        --key "_launch" "${binding},none,Launch ${APP_NAME}" || return 1

    # Also add an Actions line to the .desktop file so KDE can map it.
    if ! grep -q "^Actions=" "$DESKTOP_FILE"; then
        printf '\nActions=_launch;\n\n[Desktop Action _launch]\nName=Launch %s\nExec=%s\n' \
            "$APP_NAME" "$DESKTOP_EXEC" >> "$DESKTOP_FILE" || return 1
    fi

    # Rebuild KDE's system config cache.
    if   command -v kbuildsycoca6 &>/dev/null; then kbuildsycoca6 2>/dev/null || true
    elif command -v kbuildsycoca5 &>/dev/null; then kbuildsycoca5 2>/dev/null || true
    fi

    # Pick the correct global-accel restart commands for the detected Plasma version.
    local restart_hint
    if [[ "$kwrite" == "kwriteconfig6" ]]; then
        restart_hint="kquitapp6 kglobalaccel && kstart6 kglobalaccel"
    else
        restart_hint="kquitapp5 kglobalaccel && kstart5 kglobalaccel"
    fi

    echo "Registered KDE Plasma shortcut → Meta+Shift+R"
    echo "You may need to log out and back in (or run: $restart_hint) for the shortcut to activate."
}

install_hyprland_shortcut() {
    local config="${XDG_CONFIG_HOME:-$HOME/.config}/hypr/hyprland.conf"
    local begin_marker="# BEGIN Screen Ruler"
    local end_marker="# END Screen Ruler"

    if [[ ! -f "$config" ]]; then
        echo "Hyprland config not found at $config"
        return 1
    fi

    # Already has a marked block — check if it's already up-to-date, else update it.
    if grep -qF "$begin_marker" "$config"; then
        if ! grep -qF "$end_marker" "$config"; then
            echo "Hyprland: malformed Screen Ruler block in $config (missing END marker); skipping."
            return 1
        fi
        local block
        block="$(awk -v b="$begin_marker" -v e="$end_marker" \
            '$0==b{f=1;next} $0==e{f=0;next} f{print}' "$config")"
        if echo "$block" | grep -qF "$EXEC_PATH"; then
            echo "Hyprland: shortcut already up to date in $config"
            return
        fi
        # Block exists but points to a different path — update it below.
    elif grep -qE "bind.*exec.*screen-ruler" "$config"; then
        echo "Hyprland: screen-ruler binding already present in $config"
        return
    fi

    local backup="${config}.bak.$(date +%Y%m%d%H%M%S)"
    cp "$config" "$backup"

    # Remove any existing marked block, then append a fresh one.
    local tmp
    tmp="$(mktemp)"
    awk -v begin="$begin_marker" -v end="$end_marker" '
        $0 == begin { in_block=1; next }
        $0 == end   { in_block=0; next }
        !in_block   { print }
    ' "$config" > "$tmp"

    printf '\n%s\nbind = $mainMod SHIFT, R, exec, "%s"\n%s\n' \
        "$begin_marker" "$EXEC_PATH" "$end_marker" >> "$tmp"
    # Write back to the original path so symlinks and file permissions are preserved.
    cat "$tmp" > "$config" && rm -f "$tmp"

    echo "Added Hyprland binding to $config → $SHORTCUT_DISPLAY"
    echo "Backup saved at $backup"
    echo "Reload your config (hyprctl reload) to activate."
}

install_sway_shortcut() {
    local config="${XDG_CONFIG_HOME:-$HOME/.config}/sway/config"
    local begin_marker="# BEGIN Screen Ruler"
    local end_marker="# END Screen Ruler"

    if [[ ! -f "$config" ]]; then
        echo "Sway config not found at $config"
        return 1
    fi

    if grep -qF "$begin_marker" "$config"; then
        if ! grep -qF "$end_marker" "$config"; then
            echo "Sway: malformed Screen Ruler block in $config (missing END marker); skipping."
            return 1
        fi
        local block
        block="$(awk -v b="$begin_marker" -v e="$end_marker" \
            '$0==b{f=1;next} $0==e{f=0;next} f{print}' "$config")"
        if echo "$block" | grep -qF "$EXEC_PATH"; then
            echo "Sway: shortcut already up to date in $config"
            return
        fi
    elif grep -qE "bindsym.*exec.*screen-ruler" "$config"; then
        echo "Sway: screen-ruler binding already present in $config"
        return
    fi

    local backup="${config}.bak.$(date +%Y%m%d%H%M%S)"
    cp "$config" "$backup"

    local tmp
    tmp="$(mktemp)"
    awk -v begin="$begin_marker" -v end="$end_marker" '
        $0 == begin { in_block=1; next }
        $0 == end   { in_block=0; next }
        !in_block   { print }
    ' "$config" > "$tmp"

    # shellcheck disable=SC2016
    printf '\n%s\nbindsym $mod+Shift+r exec "%s"\n%s\n' \
        "$begin_marker" "$EXEC_PATH" "$end_marker" >> "$tmp"
    # Write back to the original path so symlinks and file permissions are preserved.
    cat "$tmp" > "$config" && rm -f "$tmp"

    echo "Added Sway binding to $config → $SHORTCUT_DISPLAY"
    echo "Backup saved at $backup"
    echo "Run 'swaymsg reload' to activate."
}

# --- Register shortcut ------------------------------------------------------

shortcut_ok=true
case "$DE" in
    gnome)    install_gnome_shortcut    || shortcut_ok=false ;;
    kde)      install_kde_shortcut      || shortcut_ok=false ;;
    hyprland) install_hyprland_shortcut || shortcut_ok=false ;;
    sway)     install_sway_shortcut     || shortcut_ok=false ;;
    *)        shortcut_ok=false ;;
esac

if [[ "$shortcut_ok" == false ]]; then
    echo
    echo "Could not register shortcut automatically for this desktop environment."
    echo "Bind '$EXEC_PATH' to your preferred shortcut manually."
    echo "See https://github.com/Genymobile/screen-ruler/blob/main/docs/manual-shortcut-setup.md"
else
    echo
    echo "Done. Press $SHORTCUT_DISPLAY to launch $APP_NAME."
fi
