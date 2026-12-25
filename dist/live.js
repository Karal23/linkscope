// Public snapshot and time series. The server chooses which sources are visible.
'use strict'

let nodes = [], links = [], routes = [], nodeById = new Map()
let liveNow = 0, now = 0, paused = false
let snapshot, structure, polling = false, disconnected = false
const isLive = () => !disconnected && !paused
function connectionStatus(message = '') {
  const state = paused ? 'Paused' : disconnected ? 'Disconnected' : ''
  const stamp = liveNow ? ' · '+time(now)+' UTC+8' : ''
  sheet.classList.toggle('stale',!!state)
  panelShell.status(state ? state+stamp : message)
}
const dials = new Map()
const pending = new Map()
const escapeHtml = value => String(value).replace(/[&<>"']/g, ch =>
  ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'})[ch])

async function requestData(path) {
  const response = await window.sessionFetch(path,{cache:'no-store',signal:AbortSignal.timeout(10000)})
  if (!response.ok) throw new Error('HTTP '+response.status)
  return response.json()
}

// One entry per measured path, including each fixed carrier or live access source.
// Keep the original link objects shared between paths for the echo animation.
function pathsOf(data) {
  const byId = new Map(data.links.map(l => [l.id,l]))
  const used = new Set()
  const paths = []
  function add(key,name,hops,entry,summary) {
    const ids = hops.length ? [hops[0].from,...hops.map(h=>h.to)] : [entry]
    const ms = hops.map(h=>h.reading.latency ?? null)
    const total = ms.length && ms.every(v=>v != null) ? sum(ms) : null
    const normal = hops.map(h=>h.baseline)
    const baseline = normal.length && normal.every(v=>v != null) ? sum(normal) : null
    paths.push({key,name,hops,nodes:ids,ms,rtt:total,baseline,summary})
    for (const h of hops) used.add(h.id)
  }
  for (const route of data.routes) {
    for (const ids of route.paths.length ? route.paths : [route.tail]) {
      const hops = ids.map(id=>byId.get(id))
      const prefix = hops.length > route.tail.length ? hops[0] : null
      let name = route.name
      const query = {kind:'summary',id:route.id,version:route.version}
      if (prefix) {
        const source = nodeById.get(prefix.from)
        name += ' · '+source.name
        if (prefix.referenceId) query.carrier = prefix.referenceId
        else query.peer = prefix.id
      }
      add('route/'+route.id+'/'+(prefix?.id || ''),name,hops,route.entry,query)
    }
  }
  for (const l of data.links) {
    if (!used.has(l.id)) add('link/'+l.id,l.name,[l],l.from,linkQuery(l))
  }
  // Standalone machines can be inspected before any paths are set up.
  if (!paths.length) for (const n of data.nodes) add('node/'+n.id,n.name,[],n.id,null)
  return paths
}

function linkQuery(link) {
  if (link.referenceId) return {kind:'reference',id:link.referenceId}
  if (link.sourceIp) return {kind:'peer',id:link.id}
  return {kind:'link',id:link.id,version:link.version}
}

function series(query,minutes) {
  return new URLSearchParams({...query,minutes,resolution:'dial'}).toString()
}

function linkSeries(link) {
  const query = linkQuery(link)
  if (nodeId) query.step = 300
  return series(query,1440)
}
const hostSeries = id => series({kind:'host',id,step:300},1440)
const getDial = link => dials.get(linkSeries(link))?.data
const getHostDial = id => dials.get(hostSeries(id))?.data
const hourSeries = route => route.summary && series(route.summary,60)
const getHour = route => dials.get(hourSeries(route))?.data

function activeSeries() {
  if (nodeId) {
    const keys = links.filter(l=>l.mode && (l.from === nodeId || l.to === nodeId)).map(linkSeries)
    if (nodeById.get(nodeId)?.kind === 'agent') keys.unshift(hostSeries(nodeId))
    return keys
  }
  const route = routes[chosen?.route ?? turn?.next ?? selected]
  if (!route) return []
  return [...route.hops.filter(l=>l.mode).map(linkSeries),hourSeries(route)].filter(Boolean)
}

let historyRequest = 0
let historyFrame
function showHistory() {
  if (erasing || turn || historyFrame) return
  historyFrame = requestAnimationFrame(() => {
    historyFrame = null
    if (!erasing && !turn) refreshReadings(true)
  })
}

async function loadDials() {
  const request = ++historyRequest
  const end = liveNow, minute = Math.floor(end/60000), revision = snapshot.revision
  const keys = activeSeries()
  const missing = keys.filter(key => dials.get(key)?.minute !== minute)
  if (!missing.length) {
    if (nodes.length) connectionStatus()
    return
  }
  // Limit parallel reads when a hub has many neighbours. A quick revisit can
  // share a pending request, but an old response must never repaint a new route.
  async function worker() {
    while (missing.length && request === historyRequest) {
      const key = missing.shift()
      const ticket = revision+':'+minute+':'+key
      if (!pending.has(ticket)) {
        const job = requestData('/api/v1/history?'+key+'&end='+end)
          .finally(()=>pending.delete(ticket))
        pending.set(ticket,job)
      }
      try {
        const data = await pending.get(ticket)
        if (snapshot.revision===revision && minute===Math.floor(liveNow/60000)) {
          dials.set(key,{minute,data})
          if (nodeId && request===historyRequest) showHistory()
        }
      } catch {
        // Discard old buckets instead of labelling them with the current time.
        if (request===historyRequest) dials.delete(key)
      }
    }
  }
  await Promise.all(Array.from({length:Math.min(4,missing.length)},worker))
  if (request!==historyRequest) return
  if (!nodeId || keys.some(k=>!dials.has(k))) showHistory()
  connectionStatus(keys.some(k=>!dials.has(k)) ? 'History unavailable' : '')
}

function updateShell() {
  panelShell.update(snapshot,routes,selected,nodeId)
}

function accept(data) {
  const firstSnapshot = !snapshot
  const previous = routes[selected]?.key
  const topology = JSON.stringify([data.revision,data.accessRole,data.nodes.map(n=>[n.id,n.name]),
    data.links.map(l=>[l.id,l.from,l.to]),data.routes.map(r=>r.paths)])
  const reset = topology !== structure
  structure = topology
  snapshot = data
  disconnected = false
  liveNow = data.now
  now = localMinute(liveNow)
  nodes = data.nodes
  links = data.links
  nodeById = new Map(nodes.map(n=>[n.id,n]))
  routes = pathsOf(data)
  selected = Math.max(0,routes.findIndex(r=>r.key===previous))
  if (reset) {
    const keepSelection = chosen || (pinned?.route != null && pinned.hop == null)
    chosen = keepSelection && routes[selected]?.key === previous ?
      {route:selected,name:routeName(selected),tile:0} : null
    dials.clear()
    turn = null
    nodeId = addressNode()
    if (nodeId && !routes[selected]?.nodes.includes(nodeId)) {
      selected = Math.max(0,routes.findIndex(r=>r.nodes.includes(nodeId)))
    }
    layout(firstSnapshot)
  } else if (!erasing) {
    refreshReadings(false)
  }
  connectionStatus(nodes.length ? '' : 'No nodes configured')
  updateShell()
  for (const [key,entry] of dials) {
    if (entry.minute < Math.floor(liveNow/60000)-1) dials.delete(key)
  }
  if (!reset && !erasing) loadDials()
}

// WebKit can report the paper stylesheet loaded while the menu stylesheet
// is still blocking both. Measure the SVG only after the first layout.
const paperStyle = new Promise(resolve => {
  const observer = new ResizeObserver(() => {
    observer.disconnect()
    resolve()
  })
  observer.observe(document.getElementById('sheet'))
})
const drawingReady = Promise.all([paperStyle,
  new Promise(resolve => document.addEventListener('DOMContentLoaded',resolve,{once:true}))])

async function poll() {
  if (polling || paused || document.hidden) return
  polling = true
  try {
    const data = await requestData('/api/v1/state?trend=all')
    await drawingReady
    if (!paused) accept(data)
  } catch (error) {
    await drawingReady
    console.error(error)
    disconnected = true
    connectionStatus()
    // A cached page can open even when the tunnel can't reach the panel.
    if (!snapshot && navigator.serviceWorker?.controller) {
      const online = await fetch('/manifest.webmanifest',{cache:'no-store',signal:AbortSignal.timeout(4000)})
        .then(response=>response.ok).catch(()=>false)
      if (!online) location.replace('/offline.html')
    }
  } finally {
    polling = false
  }
}

function setPaused(value) {
  paused = value
  connectionStatus()
  if (!paused) poll()
}

document.addEventListener('visibilitychange',poll)
window.addEventListener('online',poll)
setInterval(poll,5000)
poll()
