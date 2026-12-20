const developmentResponse = {
  '/system/bin/cat /data/adb/rezygisk/state.json': {
    errno: 0,
    stdout: `
      {
        "root": "KernelSU",
        "monitor": {
          "state": "0"
        },
        "rezygiskd": {
          "64": {
            "state": 1,
            "modules": ["immense_cool", "rezygisk_module"]
          },
          "32": {
            "state": 1,
            "modules": ["immense_cool", "rezygisk_module"]
          }
        },
        "zygote": {
          "64": 1,
          "32": 1
        }
      }
    `,
    stderr: ''
  },
  'cat /data/adb/modules/rezygisk/module.prop': {
    errno: 0,
    stdout: 'version=v1.0.0 (505-7e3db00-release)',
    stderr: ''
  },
  'cat /data/adb/rezygisk/treat_wheel/state': {
    errno: 0,
    stdout: 'disable_revanced_mounts_umount=true\ndisable_denylist_logic_inversion=true\n',
    stderr: ''
  },
  'cat /data/adb/rezygisk/treat_wheel/status': {
    errno: 0,
    stdout: 'hiding\n',
    stderr: ''
  },
  '/system/bin/uname -r': {
    errno: 0,
    stdout: '4.19.325-DeepMoonX-d8a7145-128',
    stderr: ''
  },
  '/system/bin/getprop ro.build.version.release': {
    errno: 0,
    stdout: '14',
    stderr: ''
  },
  'module_lister': {
    errno: 0,
    stdout: 'Really Cool Module\n\nSome ReZygisk Module',
    stderr: ''
  },
  '/system/bin/ls /data/adb/modules/rezygisk/webroot/lang': {
    errno: 0,
    stdout: 'ar_EG.json\nde_DE.json\nes_AR.json\nid_ID.json\nja_JP.json\npt_BR.json\ntr_TR.json\nvi_VN.json\nen_US.json\nes_MX.json\nit_IT.json\nko_KR.json\nru_RU.json\nuk_UA.json\nzh_CN.json',
    stderr: ''
  }
}

export function getDevelopmentExecResponse(command) {
  if (developmentResponse[command]) {
    return developmentResponse[command]
  }

  if (command.includes('printf % ; if test -f')) {
    return developmentResponse['module_lister']
  }

  if (command.startsWith('mkdir -p /data/adb/rezygisk/treat_wheel && echo "') && command.includes('/data/adb/rezygisk/treat_wheel/state')) {
    return { errno: 0, stdout: '', stderr: '' }
  }

  if (command === 'test -f /data/adb/modules/rezygisk/disable') {
    return { errno: 1, stdout: '', stderr: '' }
  }

  if (command === 'rm -rf /data/adb/rezygisk/treat_wheel/status') {
    return { errno: 0, stdout: '', stderr: '' }
  }

  return { errno: -1, stdout: '', stderr: 'Command not found in development response' }
}