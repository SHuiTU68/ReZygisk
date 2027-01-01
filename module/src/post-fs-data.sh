#!/system/bin/sh

set -e

MODDIR=${0%/*}
if [ "$ZYGISK_ENABLED" ]; then
  exit 0
fi

cd "$MODDIR"

if [ "$(which magisk)" ]; then
  for file in ../*; do
    if [ -d "$file" ] && [ -d "$file/zygisk" ] && ! [ -f "$file/disable" ]; then
      if [ -f "$file/post-fs-data.sh" ]; then
        cd "$file"
        log -p i -t "zygisk-sh" "Manually trigger post-fs-data.sh for $file"

        # INFO: Don't propagate errexit
        set +e

        sh "$(realpath ./post-fs-data.sh)"

        # INFO: Re-enable errexit
        set -e

        cd "$MODDIR"
      fi
    fi
  done
fi

create_sys_perm() {
  mkdir -p $1
  chmod 555 $1
  chcon u:object_r:system_file:s0 $1
}

stage_bridge_lib() {
  for sub in lib lib64; do
    dir="$TMP_PATH/$sub"
    if [ -d "$dir" ]; then
      chmod 755 "$dir"
      chcon u:object_r:system_file:s0 "$dir"
    fi

    src="$MODDIR/$sub/libsys_bridge.so"
    dst="$dir/libsys_bridge.so"
    if [ -f "$src" ]; then
      mkdir -p "$dir"
      chmod 755 "$dir"
      chcon u:object_r:system_file:s0 "$dir"
      cp -f "$src" "$dst"
      chmod 600 "$dst"
      chown 0:0 "$dst"
      chcon u:object_r:system_file:s0 "$dst"
    else
      rm -f "$dst"
    fi
  done
}

export TMP_PATH=/data/adb/rezygisk
TW_STATE_BACKUP=/data/adb/.rezygisk_treat_wheel_state
if [ -f "$TMP_PATH/treat_wheel/state" ]; then
  cp -f "$TMP_PATH/treat_wheel/state" "$TW_STATE_BACKUP"
fi

rm -rf "$TMP_PATH"

mkdir -p "$TMP_PATH/treat_wheel"
chcon u:object_r:system_file:s0 "$TMP_PATH/treat_wheel"

# INFO: Exec targets that the resident init lifecycle bridge should report to the monitor
cat > "$TMP_PATH/init_targets" <<'EOF'
name=app_process
name=app_process32
name=app_process64
path=/system_ext/bin/tango_translator
EOF
chmod 644 "$TMP_PATH/init_targets"
chcon u:object_r:system_file:s0 "$TMP_PATH/init_targets"

create_sys_perm $TMP_PATH
stage_bridge_lib

if [ -f "$TW_STATE_BACKUP" ]; then
  mv -f "$TW_STATE_BACKUP" "$TMP_PATH/treat_wheel/state"
else
  touch "$TMP_PATH/treat_wheel/state"
fi
chmod 644 "$TMP_PATH/treat_wheel/state"
rm -f "$TMP_PATH/treat_wheel/status"

# INFO: We need to cleanup the module.prop to its default state before ReZygisk writes to it
#         so that it never duplicates the module status in there.
cp "$MODDIR/module.prop.bak" "$MODDIR/module.prop"

# INFO: Utilize the one with the biggest output, as some devices with Tango have the full list
#         in ro.product.cpu.abilist but others only have a subset there, and the full list in
#         ro.system.product.cpu.abilist
CPU_ABIS_PROP1=$(getprop ro.system.product.cpu.abilist)
CPU_ABIS_PROP2=$(getprop ro.product.cpu.abilist)

if [ "${#CPU_ABIS_PROP2}" -gt "${#CPU_ABIS_PROP1}" ]; then
  CPU_ABIS=$CPU_ABIS_PROP2
else
  CPU_ABIS=$CPU_ABIS_PROP1
fi

if [[ "$CPU_ABIS" == *"arm64-v8a"* || "$CPU_ABIS" == *"x86_64"* ]]; then
  ./bin/zygisk-ptrace64 monitor &
else
  # INFO: Device is 32-bit only

  ./bin/zygisk-ptrace32 monitor &
fi

exit 0
