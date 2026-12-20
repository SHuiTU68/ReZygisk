#!/system/bin/sh

set -e

export TMP_PATH=/data/adb/rezygisk
rm -rf "$TMP_PATH"

rm -rf /data/adb/treat_wheel
rm -f /data/adb/.rezygisk_treat_wheel_state

rm -f /data/adb/service.d/rezygisk.sh

# INFO: Only removes if dir is empty
rmdir /data/adb/service.d

exit 0
