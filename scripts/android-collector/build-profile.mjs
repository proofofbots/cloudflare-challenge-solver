import { cpSync, existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const root = resolve(here, '..', '..')
const collectedPath = resolve(process.argv[2] || join(root, 'profiles', 'vivo-x200s-collected.json'))
const baseDir = join(root, 'profiles', 'mac')
const outDir = resolve(process.argv[3] || join(root, 'profiles', 'android-vivo-x200s'))
const configPath = resolve(process.argv[4] || join(here, 'devices', 'vivo-x200s.json'))

const collected = JSON.parse(readFileSync(collectedPath, 'utf8'))
const readJson = (path) => JSON.parse(readFileSync(path, 'utf8'))
const writeJson = (name, value) => writeFileSync(join(outDir, name), JSON.stringify(value, null, 1) + '\n')
const config = readJson(configPath)
const shapePatch = readJson(resolve(here, config.shapePatch))
const canvasPatch = readJson(resolve(here, config.canvasPatch))

if (existsSync(outDir)) rmSync(outDir, { recursive: true, force: true })
cpSync(baseDir, outDir, { recursive: true })

const nav = collected.navigator
const uaData = collected.uaData
const screenInfo = collected.screen
const win = collected.window

writeJson('profile.json', {
  userAgent: nav.userAgent,
  platform: nav.platform,
  languages: nav.languages,
  hardwareConcurrency: nav.hardwareConcurrency,
  deviceMemory: nav.deviceMemory,
  screen: {
    width: screenInfo.width,
    height: screenInfo.height,
    availWidth: screenInfo.availWidth,
    availHeight: screenInfo.availHeight,
    colorDepth: screenInfo.colorDepth,
    availLeft: screenInfo.availLeft ?? config.screen.availLeft,
    availTop: screenInfo.availTop ?? config.screen.availTop,
  },
  window: {
    innerWidth: win.innerWidth,
    innerHeight: win.innerHeight,
    outerWidth: win.outerWidth,
    outerHeight: win.outerHeight,
    devicePixelRatio: win.devicePixelRatio,
  },
})

writeJson('user-agent-data.json', {
  brands: uaData.brands,
  mobile: uaData.mobile,
  platform: uaData.platform,
  highEntropy: {
    architecture: uaData.highEntropy.architecture,
    bitness: uaData.highEntropy.bitness,
    formFactors: uaData.highEntropy.formFactors,
    fullVersionList: uaData.highEntropy.fullVersionList,
    model: uaData.highEntropy.model,
    platformVersion: uaData.highEntropy.platformVersion,
    uaFullVersion: uaData.highEntropy.uaFullVersion,
    wow64: uaData.highEntropy.wow64,
  },
})

writeJson('navigator.json', {
  vendor: nav.vendor,
  vendorSub: nav.vendorSub,
  productSub: nav.productSub,
  deviceMemory: nav.deviceMemory,
  cpuPerformance: nav.cpuPerformance,
  maxTouchPoints: nav.maxTouchPoints,
  pdfViewerEnabled: nav.pdfViewerEnabled,
  cookieEnabled: nav.cookieEnabled,
  onLine: nav.onLine,
  doNotTrack: nav.doNotTrack,
})

writeJson('plugins.json', {
  mimeTypes: collected.plugins?.mimeTypes || [],
  plugins: collected.plugins?.plugins || [],
})

writeJson('keyboard-layout-us.json', collected.keyboard || [])

const machine = readJson(join(baseDir, 'machine.json'))
machine.battery = collected.battery
machine.connection = {
  downlink: collected.connection.downlink,
  effectiveType: collected.connection.effectiveType,
  rtt: collected.connection.rtt,
  saveData: collected.connection.saveData,
  type: collected.connection.type || 'wifi',
  downlinkMax: collected.connection.downlinkMax ?? null,
  pin: true,
}
const webgpu = collected.webgpu
machine.gpu = {
  preferredFormat: webgpu.preferredFormat,
  wgslFeatures: webgpu.wgslFeatures,
  adapter: webgpu.adapter,
  fallbackAdapter: webgpu.fallbackAdapter,
  device: webgpu.device,
}
machine.voices = collected.voices || []
machine.mediaDevices = (collected.mediaDevices || []).map(({ kind, label, deviceId, groupId }) => ({ kind, label, deviceId, groupId }))
machine.windowPosition = { screenX: win.screenX, screenY: win.screenY }
machine.jsHeapSizeLimit = collected.performance.memory.jsHeapSizeLimit
machine.storageQuota = collected.storage.estimate.quota
machine.audioContext = {
  sampleRate: collected.audio.sampleRate,
  baseLatency: collected.audio.baseLatency,
  outputLatency: collected.audio.outputLatency,
  maxChannelCount: collected.audio.maxChannelCount,
  channelCount: collected.audio.channelCount,
}
machine.timeZone = collected.intl.timeZone
const mf = collected.mediaFeatures
machine.mediaFeatures = {
  'prefers-color-scheme': mf['prefers-color-scheme: dark'] ? 'dark' : 'light',
  'forced-colors': mf['forced-colors: active'] ? 'active' : 'none',
  'prefers-contrast': mf['prefers-contrast: more'] ? 'more' : 'no-preference',
  'prefers-reduced-motion': mf['prefers-reduced-motion: reduce'] ? 'reduce' : 'no-preference',
  'inverted-colors': mf['inverted-colors: inverted'] ? 'inverted' : 'none',
  'prefers-reduced-transparency': mf['prefers-reduced-transparency: reduce'] ? 'reduce' : 'no-preference',
  hover: mf['hover: none'] ? 'none' : 'hover',
  'any-hover': mf['any-hover: none'] ? 'none' : 'hover',
  pointer: mf['pointer: coarse'] ? 'coarse' : 'fine',
  'any-pointer': mf['any-pointer: coarse'] ? 'coarse' : 'fine',
  'display-mode': 'browser',
  'color-gamut': mf['color-gamut'],
  'dynamic-range': mf['dynamic-range'],
  'video-dynamic-range': mf['video-dynamic-range: high'] ? 'high' : 'standard',
  update: 'fast',
}
for (const [query, matches] of Object.entries(mf)) {
  if (typeof matches === 'boolean') machine.mediaFeatures[query] = matches
}
machine.decodingInfo = collected.decodingInfo
machine.mediaSourceTypes = collected.mediaSupport.mediaSource
machine.canPlayType = collected.mediaSupport.canPlayType
const permissionStates = {}
for (const [name, state] of Object.entries(collected.permissions || {})) {
  if (typeof state === 'string' && ['granted', 'denied', 'prompt'].includes(state)) permissionStates[name] = state
}
machine.permissionStates = permissionStates
machine.source = {
  collector: 2,
  manifest: config.name,
  collectedAt: collected.meta.collectedAt.slice(0, 10),
  userAgent: nav.userAgent,
}
writeJson('machine.json', machine)

writeJson('fonts-linux.json', {
  description: 'Font families that Chrome resolves through local() on the collected machine.',
  ...config.fonts,
})

const computedStyle = readJson(join(outDir, 'computed-style-chrome-158.json'))
for (const [name, value] of Object.entries(config.computedFixes || {})) {
  const entry = computedStyle.values.find(([property]) => property === name)
  if (entry) entry[1] = value
}
writeJson('computed-style-chrome-158.json', computedStyle)

const canvasProfile = readJson(join(outDir, 'canvas-chrome-158-linux.json'))
canvasProfile.reads[canvasPatch.key] = canvasPatch.value
writeJson('canvas-chrome-158-linux.json', canvasProfile)

const shapeProfile = readJson(join(outDir, 'shape-chrome-159.json'))
shapeProfile.page.order = shapePatch.page.order
shapeProfile.page.globals = shapePatch.page.globals
for (const [name, iface] of Object.entries(shapePatch.page.interfaces)) shapeProfile.page.interfaces[name] = iface
shapeProfile.page.values = shapePatch.page.values
writeFileSync(join(outDir, 'shape-chrome-159.json'), JSON.stringify(shapeProfile) + '\n')

const gl1 = collected.webgl.webgl
const gl2 = collected.webgl.webgl2
const glContext = (info) => ({
  version: info.version,
  shadingLanguageVersion: info.shadingLanguageVersion,
  extensions: info.extensions,
  parameters: info.parameters,
  extensionParameters: info.extensionParameters,
  precision: info.precision,
  ...(info.renderbufferSamples ? { renderbufferSamples: info.renderbufferSamples } : {}),
})
writeJson('webgl-chrome-158-llvmpipe.json', {
  description: `WebGL limits and strings of Chrome/${collected.uaData.highEntropy.uaFullVersion} on ${nav.platform} with ${gl1.unmaskedRenderer}, from the environment collector.`,
  defaultPowerPreference: gl1.contextAttributes.powerPreference || 'default',
  webgl: glContext(gl1),
  webgl2: glContext(gl2),
  extraExtensionConstants: {},
  astcProfiles: gl2.astcProfiles || gl1.astcProfiles || ['ldr', 'hdr'],
})

const parseOffer = (sdp) => {
  const lines = sdp.replace(/\r/g, '').split('\n').filter(Boolean)
  const sections = { session: [] }
  let current = 'session'
  for (const line of lines) {
    if (line.startsWith('m=')) {
      const kind = line.slice(2).split(' ')[0]
      current = kind
      sections[current] = []
    }
    if (current === 'session') {
      if (line.startsWith('o=- ')) sections.session.push('o=- {session} 2 IN IP4 127.0.0.1')
      else if (line.startsWith('a=group:BUNDLE')) sections.session.push('a=group:BUNDLE {mids}')
      else sections.session.push(line)
      continue
    }
    if (line.startsWith('a=ice-ufrag:')) sections[current].push('a=ice-ufrag:{ufrag}')
    else if (line.startsWith('a=ice-pwd:')) sections[current].push('a=ice-pwd:{password}')
    else if (line.startsWith('a=fingerprint:sha-256 ')) sections[current].push('a=fingerprint:sha-256 {fingerprint}')
    else if (line.startsWith('a=mid:')) sections[current].push('a=mid:{mid}')
    else if (line.startsWith('a=candidate:')) continue
    else sections[current].push(line)
  }
  return sections
}

const rtc = collected.webrtc
writeJson('webrtc-chrome-158.json', {
  audioCodecs: rtc.capabilities.audio.codecs,
  videoCodecs: rtc.capabilities.video.codecs,
  audioHeaderExtensions: rtc.capabilities.audio.headerExtensions.map((item) => item.uri),
  videoHeaderExtensions: rtc.capabilities.video.headerExtensions.map((item) => item.uri),
  offer: parseOffer(rtc.offer),
})

console.log(`wrote ${outDir}`)
