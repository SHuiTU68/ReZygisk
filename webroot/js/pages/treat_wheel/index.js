import { exec, toast } from '../../kernelsu.js'

import { whichCurrentPage } from '../navbar.js'
import { getStrings } from '../pageLoader.js'
import utils from '../utils.js'

const STATE_PATH = '/data/adb/rezygisk/treat_wheel/state'
const STATUS_PATH = '/data/adb/rezygisk/treat_wheel/status'

const HidingState = {
  isIgnoring: false,
  isSpoofingProps: false,
  isHidingGSI: false,
  isHidingZygoteLeak: false,
  isMapsHiding: false,
  isRevancedMountsUmount: false,
  isCustomFontLoading: false,
  isDenylistLogicInversion: false,
  isModuleLoadingTracesHiding: false,
  isFridaTracesHiding: false
}

const switches = [
  { key: 'ignoring', field: 'isIgnoring', id: 'tw_ignore_switch' },
  { key: 'disable_prop_spoofing', field: 'isSpoofingProps', id: 'tw_disable_prop_spoofing_switch' },
  { key: 'disable_gsi_hiding', field: 'isHidingGSI', id: 'tw_disable_gsi_hiding_switch' },
  { key: 'disable_zygote_mountinfo_leak_fixing', field: 'isHidingZygoteLeak', id: 'tw_disable_zygote_mountinfo_leak_fixing_switch' },
  { key: 'disable_maps_hiding', field: 'isMapsHiding', id: 'tw_disable_maps_hiding_switch' },
  { key: 'disable_revanced_mounts_umount', field: 'isRevancedMountsUmount', id: 'tw_disable_revanced_mounts_umount_switch' },
  { key: 'disable_custom_font_loading', field: 'isCustomFontLoading', id: 'tw_disable_custom_font_loading_switch' },
  { key: 'disable_denylist_logic_inversion', field: 'isDenylistLogicInversion', id: 'tw_disable_denylist_logic_inversion_switch' },
  { key: 'disable_module_loading_traces_hiding', field: 'isModuleLoadingTracesHiding', id: 'tw_disable_module_loading_traces_hiding_switch' },
  { key: 'disable_frida_traces_hiding', field: 'isFridaTracesHiding', id: 'tw_disable_frida_traces_hiding_switch' }
]

let lastRootImpl = null

async function _loadState() {
  const result = await exec(`cat ${STATE_PATH}`)
  if (result.errno !== 0) {
    toast('Error getting state of Treat Wheel!')

    return false
  }

  Object.keys(HidingState).forEach((key) => HidingState[key] = false)

  result.stdout.split('\n').forEach((line) => {
    const separator = line.indexOf('=')
    if (separator === -1) return

    const key = line.slice(0, separator).trim()
    const value = line.slice(separator + 1).trim() === 'true'

    const entry = switches.find((item) => item.key === key)
    if (entry) HidingState[entry.field] = value
  })

  return true
}

function _serializeState() {
  let state = ''

  if (HidingState.isIgnoring) state += 'ignoring=true\n'
  if (HidingState.isSpoofingProps) state += 'disable_prop_spoofing=true\n'
  if (HidingState.isHidingGSI) state += 'disable_gsi_hiding=true\n'
  if (HidingState.isHidingZygoteLeak) state += 'disable_zygote_mountinfo_leak_fixing=true\n'
  if (HidingState.isMapsHiding) state += 'disable_maps_hiding=true\n'
  if (HidingState.isRevancedMountsUmount) state += 'disable_revanced_mounts_umount=true\n'
  if (HidingState.isCustomFontLoading) state += 'disable_custom_font_loading=true\n'
  if (HidingState.isDenylistLogicInversion) state += 'disable_denylist_logic_inversion=true\n'
  if (HidingState.isModuleLoadingTracesHiding) state += 'disable_module_loading_traces_hiding=true\n'
  if (HidingState.isFridaTracesHiding) state += 'disable_frida_traces_hiding=true\n'

  return state
}

async function _writeState() {
  const result = await exec(`mkdir -p /data/adb/rezygisk/treat_wheel && echo "${_serializeState()}" > ${STATE_PATH}`)
  if (result.errno !== 0) toast('Error saving Treat Wheel state!')
}

async function _resetStatus() {
  await exec(`rm -rf ${STATUS_PATH}`)
}

async function _getRootImpl() {
  const result = await exec('/system/bin/cat /data/adb/rezygisk/state.json')
  if (result.errno !== 0) return null

  try {
    return JSON.parse(result.stdout).root
  } catch {
    return null
  }
}

async function _updateStatus(strings) {
  const statusText = document.getElementById('tw_status_text')
  const statusIcon = document.getElementById('tw_icon_state')
  if (!statusText || !statusIcon) return

  const rootCss = document.querySelector(':root')
  const disabled = (await exec('test -f /data/adb/modules/rezygisk/disable')).errno === 0

  let text = strings.status.unknown
  let color = '#766000'
  let icon = 'assets/warn.svg'

  if (disabled) {
    text = strings.status.disabled
    color = '#808080'
  } else if (HidingState.isIgnoring) {
    text = strings.status.ignoring
    color = '#808080'
  } else {
    const status = await exec(`cat ${STATUS_PATH}`)

    if (status.errno !== 0) {
      text = strings.status.unknown
      color = '#766000'
    } else if (status.stdout.trim() === 'crashed') {
      text = strings.status.crashed
      color = '#766000'
    } else if (status.stdout.trim() === 'hiding') {
      text = strings.status.working
      color = '#3a4857'
      icon = 'assets/tick.svg'
    }
  }

  rootCss.style.setProperty('--bright', color)
  statusText.innerHTML = text
  statusIcon.innerHTML = `<img class="brightc" src="${icon}">`
}

function _setCardOpacity(switchElement, opacity) {
  if (!switchElement) return

  switchElement.parentElement.style.opacity = opacity

  const card = switchElement.parentElement.previousElementSibling
  if (card) card.style.opacity = opacity
}

function _renderSwitches() {
  switches.forEach((item) => {
    const switchElement = document.getElementById(item.id)
    if (switchElement) switchElement.checked = !!HidingState[item.field]
  })
}

function _updateButtonsState() {
  switches.forEach((item) => {
    const switchElement = document.getElementById(item.id)
    if (!switchElement) return

    if (item.key === 'ignoring') {
      switchElement.disabled = false
      _setCardOpacity(switchElement, 1)

      return
    }

    const denylistBlocked = item.key === 'disable_denylist_logic_inversion' &&
      lastRootImpl !== 'Magisk' && HidingState.isDenylistLogicInversion
    const disabled = HidingState.isIgnoring || denylistBlocked

    switchElement.disabled = disabled
    _setCardOpacity(switchElement, disabled ? 0.5 : 1)
  })
}

function _bindListeners() {
  switches.forEach((item) => {
    const switchElement = document.getElementById(item.id)
    if (!switchElement) return

    utils.addListener(switchElement, 'click', async () => {
      HidingState[item.field] = !HidingState[item.field]

      if (item.key !== 'ignoring') await _resetStatus()

      _updateButtonsState()
      await _writeState()

      if (item.key === 'ignoring') {
        const strings = await getStrings(whichCurrentPage())
        await _updateStatus(strings)
      }
    })
  })
}

export async function loadOnce() {

}

export async function loadOnceView() {
  await _loadState()
  lastRootImpl = await _getRootImpl()
  _renderSwitches()
  _updateButtonsState()

  const strings = await getStrings(whichCurrentPage())
  await _updateStatus(strings)
}

export async function onceViewAfterUpdate() {

}

export async function load() {
  _bindListeners()

  const strings = await getStrings(whichCurrentPage())

  await _loadState()
  lastRootImpl = await _getRootImpl()
  _renderSwitches()
  _updateButtonsState()
  await _updateStatus(strings)
}
