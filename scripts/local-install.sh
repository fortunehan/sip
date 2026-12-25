# [INPUT]: `git config --local sip.localInstallDir`, a signed Sip.app, scripts/macos_sign.py, PlistBuddy, ditto, pgrep. ROOT_DIR is set by the caller.
# [OUTPUT]: Functions for install-local.sh: validate the directory, install 细品.app through a verified staging copy, keep the previous copy, register it, link the CLI only over our own link.
# [POS]: Sourced by install-local.sh when this clone sets a local install directory. Never quits or opens any app. Bash 3.2 compatible.
# [PROTOCOL]: Update this header on change, then check AGENTS.md

SIP_BUNDLE_ID="ai.qiaomu.sip"
SIP_CUSTOM_APP_NAME="细品.app"

sip_fail() {
  echo "❌ $*" >&2
  return 1
}

sip_bundle_id() {
  /usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$1/Contents/Info.plist" 2>/dev/null || true
}

# Prints the directory this clone installs into, empty when unset. Fails on anything but a real, writable, absolute directory.
sip_local_install_dir() {
  local repo="$1" dir real
  dir="$(git -C "$repo" config --local --get sip.localInstallDir 2>/dev/null || true)"
  [[ -n "$dir" ]] || return 0
  [[ "$dir" == /* ]] || { sip_fail "sip.localInstallDir 必须是绝对路径"; return 1; }
  dir="${dir%/}"
  [[ -n "$dir" ]] || { sip_fail "sip.localInstallDir 不能是根目录"; return 1; }
  case "$dir/" in
    *//* | */./* | */../*) sip_fail "sip.localInstallDir 不能包含 //、. 或 .."; return 1 ;;
  esac
  [[ ! -L "$dir" ]] || { sip_fail "sip.localInstallDir 不能是软链：$dir"; return 1; }
  [[ -d "$dir" ]] || { sip_fail "sip.localInstallDir 不是已存在的目录：$dir"; return 1; }
  real="$(cd -P -- "$dir" && pwd)" || { sip_fail "无法进入 $dir"; return 1; }
  [[ "$real" == "$dir" ]] || { sip_fail "sip.localInstallDir 的路径含软链，请填写实际路径：$real"; return 1; }
  [[ -w "$dir" ]] || { sip_fail "没有写入权限：$dir"; return 1; }
  printf '%s\n' "$dir"
}

# Anything already at `path` must be a Sip bundle: never a link, never another app, never something unreadable.
sip_check_ours() {
  local path="$1" id
  [[ ! -L "$path" ]] || { sip_fail "拒绝覆盖软链：$path"; return 1; }
  [[ -e "$path" ]] || return 0
  [[ -d "$path" ]] || { sip_fail "拒绝覆盖非应用：$path"; return 1; }
  id="$(sip_bundle_id "$path")"
  [[ "$id" == "$SIP_BUNDLE_ID" ]] || { sip_fail "拒绝覆盖身份不符或未知的应用（${id:-无法读取}）：$path"; return 1; }
}

sip_is_running() {
  pgrep -f -- "$1/Contents/MacOS/Sip" >/dev/null 2>&1
}

sip_check_copy() {
  local app="$1" want_main="$2" want_cli="$3"
  [[ "$(sip_bundle_id "$app")" == "$SIP_BUNDLE_ID" ]] || { sip_fail "副本身份不符：$app"; return 1; }
  python3 -B "$ROOT_DIR/scripts/macos_sign.py" verify "$app" || { sip_fail "签名复验失败：$app"; return 1; }
  [[ "$(shasum -a 256 "$app/Contents/MacOS/Sip" | awk '{print $1}')" == "$want_main" ]] ||
    { sip_fail "主程序 SHA-256 与打包产物不一致：$app"; return 1; }
  [[ "$(shasum -a 256 "$app/Contents/MacOS/sip-cli" | awk '{print $1}')" == "$want_cli" ]] ||
    { sip_fail "sip-cli SHA-256 与构建产物不一致：$app"; return 1; }
}

# Installs `src` at `target` (DIR/细品.app): copy to DIR/.细品.app.staging, verify, keep the old copy as
# DIR/.细品.app.previous, then rename. A failed rename puts the old copy back.
sip_install_custom() {
  local src="$1" target="$2" want_main="$3" want_cli="$4"
  local dir="${target%/*}" name="${target##*/}"
  local stage="$dir/.$name.staging" backup="$dir/.$name.previous"
  [[ "$(sip_bundle_id "$src")" == "$SIP_BUNDLE_ID" ]] || { sip_fail "打包产物身份不符：$src"; return 1; }
  sip_check_ours "$target" || return 1
  sip_check_ours "$stage" || return 1
  sip_check_ours "$backup" || return 1
  if sip_is_running "$target"; then
    sip_fail "细品正在运行，请先退出：$target"
    return 1
  fi
  rm -rf -- "$stage"
  ditto "$src" "$stage"
  if ! sip_check_copy "$stage" "$want_main" "$want_cli"; then
    rm -rf -- "$stage"
    return 1
  fi
  if [[ -e "$target" ]]; then
    rm -rf -- "$backup"
    mv -- "$target" "$backup"
  fi
  if ! mv -- "$stage" "$target"; then
    if [[ -e "$backup" && ! -e "$target" ]]; then mv -- "$backup" "$target"; fi
    sip_fail "替换失败，已恢复原有版本：$target"
    return 1
  fi
  if ! sip_check_copy "$target" "$want_main" "$want_cli"; then
    rm -rf -- "$target"
    if [[ -e "$backup" ]]; then mv -- "$backup" "$target"; fi
    sip_fail "安装后复验失败，已恢复原有版本：$target"
    return 1
  fi
}

sip_register_app() {
  "${SIP_LSREGISTER:-/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister}" -f "$1"
}

# Points ~/.local/bin/sip at the installed CLI unless that would replace a file or a link that is not ours.
# Prints "linked" or "skipped".
sip_link_cli() {
  local cli="$1" link="$HOME/.local/bin/sip" current bundle
  mkdir -p "$HOME/.local/bin"
  if [[ -L "$link" ]]; then
    current="$(readlink "$link")"
    case "$current" in
      */Contents/MacOS/sip-cli) bundle="${current%/Contents/MacOS/sip-cli}" ;;
      *) echo "⚠️ 保留现有 ${link}（指向 ${current}，不是 Sip 的 CLI）" >&2; echo skipped; return 0 ;;
    esac
    if [[ -e "$bundle" && "$(sip_bundle_id "$bundle")" != "$SIP_BUNDLE_ID" ]]; then
      echo "⚠️ 保留现有 ${link}（指向其他应用）" >&2
      echo skipped
      return 0
    fi
  elif [[ -e "$link" ]]; then
    echo "⚠️ 保留现有 ${link}（不是软链）" >&2
    echo skipped
    return 0
  fi
  ln -sfn "$cli" "$link"
  echo linked
}
