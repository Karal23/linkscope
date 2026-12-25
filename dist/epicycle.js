// Epicycle drawing adapted for live Linkscope paths. See epicycle-LICENSE.txt.
'use strict'

const sum = values => values.reduce((s,n)=>s+n,0)
const time = minutes => [Math.floor(minutes / 60),minutes % 60].map(n=>String(n).padStart(2,'0')).join(':')
const localMinute = ts => (Math.floor(ts/60000)+480)%1440
let selected = 0
let departure
let pinned = null
let hover = null
const canvas = document.querySelector('#pen')
const ctx = canvas.getContext('2d')
const labels = document.querySelector('#labels').getContext('2d')
let period = 200
const bearing = ms => -90 + 360 * ms / period

const latency = v => v == null ? '—' : v.toFixed(1) + ' ms'
const rangeLabel = v => v?.p50 != null ? 'P50 '+v.p50.toFixed(1)+' · P95 '+latency(v.p95) :
  v?.n && v.status !== 'gap' ? 'Loss' : 'No data'
const routeName = i => routes[i].name + ' · ' + latency(routes[i].rtt)
const nodeName = (i,j) => nodeTitle(routes[i].nodes[j])
function linkName(i,j) {
  const hop = routes[i].hops[j]
  const base = hop.baseline == null ? '' : hop.baseline.toFixed(1)+' → '
  return nodeTitle(hop.from)+' → '+nodeTitle(hop.to)+' · '+base+latency(hop.reading.latency)
}
const button = (name, attrs) => `role="button" aria-label="${escapeHtml(name)}" ${attrs}`

const sector = () => 360/routes.length
const portAngle = i => i*sector()-60
const chord = (r,i) => {
  const a = portAngle(i)
  return routes[i].rtt == null ? '' : arc(r,a-sector()*.8*routes[i].rtt/period,a)
}
function bezel(r) {
  return routes.map((route, i) => {
    const a = portAngle(i)
    const p = point(r, a)
    return appear(`<g class="channel port" ${button(routeName(i), `data-route="${i}"`)}>` +
      path(chord(r,i), .43, 1.2, 'class="chord"') +
      circle(2,.9,1,'class="port-dot"',p) +
      circle(1,0,.82,'class="echo"',p) +
      circle(Math.min(15,Math.PI*r/routes.length),1,0,'class="hit"',p) + '</g>',1.94+i*Math.min(.065,.64/routes.length))
  }).join('') + appear(circle(4.8, 1, .85, 'id="pointer"', [r,0]),2.1)
}

// All arms rotate together except the median segment, which turns back
// four times as fast. The end of the chain traces the closed figure.
const armAngle = (shape,j,phase) => shape.turns[j]*phase+shape.offset+shape.spread[j]
function chain(shape,phase) {
  const {radii} = shape
  const pts = [[0, 0]]
  radii.forEach((r, j) => {
    const [dx,dy] = point(r,armAngle(shape,j,phase))
    pts.push([pts[j][0]+dx, pts[j][1]+dy])
  })
  return pts
}

const openingDelay = 1.98
const midPhase = 10
const smooth = t => t*t*(3-2*t)
const mix = (a,b,t) => a + (b-a)*t
const shortTurn = (a,b) => ((b-a)%360+540)%360-180
let diagram, arms, joints, trace, traceLength, plotted, turn, phaseTime

// Use a common latency scale within each path. Leave a minimum span for
// short hops and draw missing ones as gaps, never as measured zeroes.
function calibrate() {
  const s = tiles[0].s
  const max = routes.reduce((v,r)=>Math.max(v,r.rtt || 0,r.baseline || 0),0)
  period = Math.max(200,Math.ceil((max+1)/100)*100)
  for (const [i,route] of routes.entries()) {
    const {hops,ms} = route
    const normal = hops.map((h,j)=>h.baseline ?? ms[j] ?? 0)
    const floor = Math.min(s*.029,s*.16/Math.max(1,hops.length))
    const length = (v,k) => Math.max(floor,(v ?? 0)*k)
    let scale = s*.325/Math.max(1,sum(normal))
    const span = sum(ms.map((v,j)=>length(Math.max(v || 0,normal[j]),scale)))
    if (span > s*.355) scale *= (s*.355-floor*ms.length)/span
    const radii = ms.map((v,j)=>length(v ?? normal[j],scale))
    const order = normal.map((v,j)=>j).sort((a,b)=>normal[a]-normal[b])
    const turns = normal.map((v,j)=>j===order[Math.floor(order.length/2)] && ms.length>1 ? -4 : 1)
    const port = portAngle(i)
    // Separate co-rotating arms just enough to see their shared joint.
    const spread = turns.map((v,j)=> v < 0 || turns.length < 3 ? 0 :
      32*(turns.slice(0,j).filter(t=>t===1).length/(turns.length-2)-.5))
    route.shape = {radii,turns,spread,offset:0,scale,port}
    const [x,y] = chain(route.shape,midPhase).at(-1)
    route.shape.offset = port - Math.atan2(y,x)/rad
    route.times = [0]
    for (const v of ms) route.times.push(route.times.at(-1)+(v ?? 0))
  }
}

function topology(count) {
  const links = repeat(count,j =>
    `<g class="channel arm" role="button" data-hop="${j}">` +
    circle(1,.24,.7,'class="orbit normal" pathLength="1"') +
    circle(1,.16,0,'class="orbit range" pathLength="1"') +
    circle(1,.16,.8,'class="orbit live" pathLength="1"') +
    path('',.92,1.15,'class="spoke" pathLength="1"') + path('',.76,.8,'class="marks"') +
    circle(1,1,1,'class="wire"') + path('',1,1,'class="wire"') + '</g>')
  const nodes = repeat(count+1,j =>
    `<g class="channel joint" role="button" data-node="${j}">` +
    (j === 0 ? dot([0,0]) : circle(1,1,j === count ? .9 : 1.23,'class="hollow"')) +
    (j === count && j>0 ? dot([0,0]) : '') + circle(1,1,0,'class="hit"') + '</g>')
  return path('',.46,.85,'class="trace" pathLength="1"') + links + nodes
}

function geometry() {
  plotted = routes[selected]
  const {shape} = plotted
  const { radii, scale, port } = shape
  const count = radii.length
  if (!diagram.firstChild || arms.length !== count) {
    diagram.innerHTML = topology(count)
    arms = diagram.querySelectorAll('.arm')
    joints = diagram.querySelectorAll('.joint')
    trace = diagram.querySelector('.trace')
  }
  // Begin and end exactly at the last node. The pen and the stroke share
  // the same path length, even at the narrow turns near a petal's tip.
  const curve = repeat(900,k => (k ? 'L' : 'M') + chain(shape,midPhase+k*.4).at(-1))
  trace.setAttribute('d',curve+'Z')
  traceLength = trace.getTotalLength()
  document.querySelector('#pointer').setAttribute('transform',`rotate(${port})`)
  arms.forEach((el,j) => {
    const r = radii[j]
    el.dataset.route = selected
    el.setAttribute('aria-label',linkName(selected,j))
    el.classList.toggle('unknown',plotted.ms[j] == null)
    el.classList.toggle('degraded',plotted.hops[j].state === 'degraded')
    const d = line([0,0],[r,0])
    el.querySelector('.normal').setAttribute('r',(plotted.hops[j].baseline || 0)*scale)
    el.querySelector('.range').setAttribute('r',r)
    el.querySelector('.live').setAttribute('r',r)
    el.querySelector('circle.wire').setAttribute('r',r)
    el.querySelector('.spoke').setAttribute('d', d)
    el.querySelector('path.wire').setAttribute('d', d)
    const interval = 10*Math.max(1,Math.ceil(3/(10*scale)))
    const marks = repeat(Math.floor(plotted.ms[j]/interval), n => {
      const x = (n+1)*interval*scale
      const h = clamp((r-x-3)*.6,0,2.3)
      return h ? line([x,-h],[x,h]) : ''
    })
    el.querySelector('.marks').setAttribute('d', marks)
  })
  joints.forEach((el,j) => {
    el.dataset.route = selected
    el.setAttribute('aria-label',nodeName(selected,j))
    const state = nodeById.get(plotted.nodes[j]).state
    el.classList.toggle('offline',state==='offline')
    el.classList.toggle('waiting',state==='waiting')
    const near = Math.min(...radii.slice(Math.max(j-1,0),j+1))
    const r = clamp(near*.21, 1.35, clamp(tiles[0].s*.0045,2.3,3.25))
    el.firstElementChild.setAttribute('r',j === count && j ? r*2 : r)
    if (j === count && j) el.querySelector('.solid').setAttribute('r',r*.75)
    el.querySelector('.hit').setAttribute('r', clamp(near*.46,4,16))
    const name = el.querySelector('text')
    if (state === 'offline') {
      const text = name || el.appendChild(document.createElementNS(sheet.namespaceURI,'text'))
      text.textContent = nodeName(selected,j).slice(0,16)
      text.setAttribute('y',j%2 ? 13 : -13)
    } else name?.remove()
  })
  pose(midPhase)
  diagram.style.opacity = ''
  diagram.removeAttribute('aria-hidden')
}

function pose(phase) {
  const {shape} = plotted
  plotted.vertices = chain(shape,phase)
  plotted.vertices.forEach((p, j) => {
    const move = `translate(${p})`
    joints[j].setAttribute('transform', move)
    if (arms[j]) arms[j].setAttribute('transform', move + ` rotate(${armAngle(shape,j,phase)})`)
  })
}

// On both sheets midnight is at twelve. A missing sample lifts the pen.
const seriesPath = points => points.map((p,k) =>
  p == null ? '' : (points[k-1] == null ? 'M' : 'L')+p).join('')

let readings
const daySpacing = () => .59/Math.max(3,routes[selected].hops.length)
const dayTrack = j => .30 + daySpacing()*(.5+j)
const dayGrid = r => repeat(routes[selected].hops.length,j =>
  ringAt(r*dayTrack(j),Math.max(.65,1.22-j*.09),1.28,.18,.6))
// A translucent band spans P50–P95. Close each run separately so that
// neither the ink nor its fill bridges a missed reply.
function ribbon(rows) {
  let fill = '', low = [], high = []
  for (const row of [...rows, null]) {
    if (row) {
      low.push(row.low)
      high.push(row.high)
    } else if (low.length) {
      fill += 'M'+low.join('L')+'L'+high.reverse().join('L')+'Z'
      low = []
      high = []
    }
  }
  return path(fill,.088,0,'class="solid spread"') +
    path(seriesPath(rows.map(p => p?.high)),.39,.65) +
    path(seriesPath(rows.map(p => p?.low)),.9,.94,'class="median"')
}

let sweepSerial = 0
function contours(s) {
  const r = s*.4
  const {hops} = routes[selected]
  const history = hops.map(h=>getDial(h))
  readings = Array.from({length:144},(_,i)=>{
    const samples = history.map(h=>h?.points[i])
    const stamp = samples.find(Boolean)?.t
    const t = stamp == null ? (now-(143-i)*10+1440)%1440 : localMinute(stamp)
    const bands = samples.map((value,j)=>{
      if (value?.p50 == null) return null
      const base = hops[j].baseline ?? history[j].stats.p50 ?? value.p50
      const a = localMinute(value.t)/4-90
      const at = ms => point(r*(dayTrack(j)+.48*daySpacing()*Math.tanh(2.7*(ms-base)/Math.max(1,base))),a)
      return {...value,low:at(value.p50),high:at(value.p95)}
    })
    return {t,bands,samples}
  })
  const tracks = repeat(hops.length,j=>{
    const rows = readings.map(row => row.bands[j])
    return `<g class="series" data-band="${j}">` + ribbon(rows) + '</g>'
  })
  const tips = readings.at(-1).bands.map(b=>b ? dot(b.low,1.6) : '').join('')
  const a = now/4-90
  return sweep('daySweep'+(++sweepSerial),r,tracks,1.42,1.55,readings[0].t/4-90) +
    path(line(point(r*.32,a),point(r*.98,a)),.62,.8,traceAt(2.6,.39)) +
    appear(tips,2.92)
}

const spacing = () => .756/Math.max(6,routes.length)
const track = (r,i) => r*(.86-i*spacing())
function compare(s) {
  const r = s*.402
  const scale = repeat(4, i => typeset(curved('ms'+i, String(period*i/4), r*1.104, i*90-90,
    clamp(r*.07, 7, 10), .7, .52),2.05+i*.08,0))
  let ink = sweep('scaleSweep',r*1.21,path(ticks(r*.94,r*.99,20,5,r*.04),.43,.64),1.25,1.15)+scale
  routes.forEach(({ baseline,rtt }, i) => {
    const radius = track(r, i)
    const at = 1.35+i/Math.max(8,routes.length)
    const a = bearing(baseline)
    ink += `<g class="channel" ${button(routeName(i), `data-route="${i}"`)}>` +
      ringAt(radius,at,.93,.09,.6) +
      path(rtt==null ? '' : arc(radius,-90,bearing(rtt)),.67,.87,traceAt(at+.22,.8,'chord')) +
      appear(path(baseline==null ? '' : line(point(radius-2.7,a),point(radius+2.7,a)),.85,.74,'class="handoff"') +
        dot(point(radius,bearing(rtt)),1.55,rtt==null ? 0 : 1),at+1.02) +
      circle(radius, 1, r*spacing(), 'stroke="transparent"') + '</g>'
  })
  return ink
}

// Each sector follows the same path as the main dial. Repeated links keep
// their individual places here so one pulse can reach every matching path.
let probePoints, heartbeats
function probes(s) {
  const r = s*.403
  probePoints = routes.flatMap(({hops},route) => hops.map((_,hop) => {
    const angle = portAngle(route)+sector()*.65*((hop+.5)/hops.length-.5)
    return {route,hop,angle,p:point(s*.297,angle)}
  }))
  return sweep('probeSweep',r,path(ticks(r*.88,r*.99,routes.length),.5,.7),1.54,1) +
    probePoints.map(({route,hop,angle,p}) =>
      `<g class="channel" data-route="${route}" data-hop="${hop}">` +
      appear(path(line(point(s*.297-3,angle),point(s*.221,angle)),.9,.85,'class="stem" pathLength="1"') +
        circle(1.45,1,.8,'class="sample"',p),1.58+(route+hop/routes[route].hops.length)/routes.length) +
      circle(1,0,.82,'class="echo"',p) + '</g>').join('') +
    '<g class="heartbeats"></g>' +
    circle(r, 1, 0, 'class="hit" data-dial="probes"')
}

function updateProbes() {
  sheet.querySelectorAll('#probes .channel').forEach((el,i) => {
    const {route,hop} = probePoints[i]
    const h = routes[route].hops[hop]
    const missing = h.reading.latency == null
    el.classList.toggle('gap',missing)
    el.classList.toggle('alert',h.state === 'degraded' || (missing && !!h.mode))
  })
  // A silent host is distinct from a missed sample, and can affect many links.
  heartbeats = nodes.flatMap((n,i) => n.state === 'offline' || n.state === 'waiting' ?
    [{node:n,p:point(tiles[3].s*.14,360*(i+.375)/nodes.length-90)}] : [])
  const host = sheet.querySelector('#probes .heartbeats')
  const key = heartbeats.map(({node})=>node.id+'/'+node.state).join(',')
  if (host.dataset.key === key) return
  const at = host.dataset.key == null ? 2.05 : 0
  if (!at) host.style.setProperty('--lead','0s')
  host.dataset.key = key
  host.innerHTML = heartbeats.map(({node,p}) => node.state === 'offline' ?
    group(...p,circle(4.2,1,.94,traceAt(at,.45)),'class="offline"') :
    appear(circle(4.2,.7,.85,'stroke-dasharray="1 2"',p),at)).join('')
}

function probeReading(dx,dy,s) {
  const dial = 'probes'
  const radius = Math.hypot(dx,dy)/s
  const distance = ({p}) => Math.hypot(p[0]-dx,p[1]-dy)
  const nearest = list => list.reduce((a,b) => distance(a) < distance(b) ? a : b)
  if (heartbeats.length && radius >= .065 && radius < .215) {
    const {node,p} = nearest(heartbeats)
    const below = node.state === 'offline' ? 'Offline' : 'Waiting'
    return {dial,name:node.name+' · '+below,above:node.name,below,mark:circle(6.8,.8,.72,'',p)}
  }
  if (!probePoints.length || radius < .215) {
    const count = links.filter(h=>h.mode).length
    const above = count+' check'+(count === 1 ? '' : 's')
    const below = probePoints.length+' hop'+(probePoints.length === 1 ? '' : 's')
    return {dial,name:above+' · '+below,above,below,mark:''}
  }
  const {route,hop,p} = nearest(probePoints)
  const h = routes[route].hops[hop], v = h.reading
  const above = nodeTitle(h.from)+' · '+nodeTitle(h.to)
  let below = v.latency != null ? latency(v.latency) :
    !h.mode ? 'Unmeasured' : h.pending ? 'Pending' : 'No sample'
  if (h.state === 'degraded') {
    const loss = v.loss ?? v.packetLoss
    const reason = v.tcpLoss > 0 ? 'Timeout '+lossRate(v.tcpLoss) :
      v.failureRate > 0 ? 'Failed '+lossRate(v.failureRate) :
      loss > 0 ? 'Loss '+lossRate(loss) : h.elevated ? 'High' : 'Degraded'
    below += ' · '+reason
  }
  return {dial,route,hop,name:routeName(route)+' · '+above+' · '+below,above,below,mark:circle(3.8,.9,.75,'',p)}
}

function minuteReading(r,ago) {
  const history = getHour(routes[selected])
  const value = history?.points[59-ago]
  if (value?.p50 == null) return null
  const base = hourTrack(r)
  const normal = history.baseline ?? history.stats.p50 ?? value.p50
  const at = ms => point(r*(base + (.91-base)*Math.tanh(4*(ms-normal)/Math.max(1,normal))),-90-ago*6)
  return {...value,low:at(value.p50),high:at(value.p95)}
}

function lastHour(s) {
  const r = s * .401
  const ink = ribbon(Array.from({length:60}, (_,i) => minuteReading(r,59-i)))
  const current = minuteReading(r,0)
  const tip = current ? dot(current.low,1.55) : ''
  return sweep('minuteSweep'+(++sweepSerial),r,ink,2.21,1.12,-84) + appear(tip,3.26)
}

// A turn is the next 365 calendar days. Count dates at UTC+8 midnight.
const calendarDay = () => Math.floor((liveNow+8*3600000)/86400000)
const dueLabel = days => days < 0 ? 'T + '+(-days)+'d' : 'T − '+days+'d'
let renewals = []

function updateRenewals() {
  const dial = sheet.querySelector('#renewals')
  const today = calendarDay()
  if (+dial.dataset.day === today) return
  const opening = !dial.dataset.day
  dial.dataset.day = today
  const r = tiles[5].s*.4, b = opening ? tiles[5].at : 0
  const bearing = days => -90+360*days/365
  const date = new Date(today*86400000)
  const scale = clamp(r/36,.72,1)
  let ink = ''
  for (let m=1;m<=12;m++) {
    const first = Date.UTC(date.getUTCFullYear(),date.getUTCMonth()+m,1)
    const days = first/86400000-today
    if (days > 365) break
    const a = bearing(days)
    ink += path(line(point(r*.88,a),point(r,a)),.45,.6,traceAt(b+.4+m*.04,.12))
    if (r >= 26 && days+15 < 350) {
      const letter = 'JFMAMJJASOND'[new Date(first).getUTCMonth()]
      ink += typeset(curved('month'+m,letter,r*.78,bearing(days+15),7*scale,0,.3),b+.6+m*.04,0)
    }
  }

  renewals = nodes.filter(n=>n.expiresOn)
    .map(n=>({name:n.name,days:Date.parse(n.expiresOn)/86400000-today}))
    .filter(n=>n.days <= 365).sort((a,b)=>a.days-b.days)
  const lanes = []
  for (const [i,term] of renewals.entries()) {
    const angle = bearing(Math.max(0,term.days))
    let lane = 0
    while (lanes[lane]?.some(a=>Math.abs(shortTurn(a,angle))*rad < .16)) lane++
    if (!lanes[lane]) lanes.push([])
    lanes[lane].push(angle)
    term.angle = angle
    term.radius = r*(.6-.12*Math.min(lane,3))
    ink += appear(dot(point(term.radius,angle),1.5*scale,.85),b+.95+i*.05)
  }
  if (renewals.length) {
    const {angle,radius,days} = renewals[0]
    const size = Math.min(9*detailScale(),Math.max(5.6,r*.245))
    dial.classList.toggle('small',r < 26)
    ink += '<g class="next-due">'+circle(4.2*scale,.7,.7,traceAt(b+1.6,.35),point(radius,angle))+'</g>' +
      typeset(curved('due',dueLabel(days),r+Math.max(r*.14,size*.77),90,size,size*.08,.6),b+1.8)
  }
  dial.innerHTML = ink
  if (!opening) printLabels(dial)
}

function renewalReading(dx,dy) {
  const angle = Math.atan2(dy,dx)/rad
  const radius = Math.hypot(dx,dy)
  let best, distance = Infinity
  for (const term of renewals) {
    const gap = Math.abs(shortTurn(term.angle,angle))*rad
    if (gap > .25) continue
    const d = Math.hypot(gap*term.radius,term.radius-radius)
    if (d < distance) {
      best = term
      distance = d
    }
  }
  if (!best) return null
  const name = best.name.length <= 10 ? best.name : best.name.slice(0,9)+'…'
  const due = dueLabel(best.days)
  const label = name+'  '+due
  const small = tiles[5].s*.4 < 26
  return {dial:'renew',name:label,above:small ? name : label,below:small ? due : ''}
}

function stroke(a, b, opacity, width) {
  ctx.globalAlpha = opacity
  ctx.lineWidth = width
  ctx.beginPath()
  ctx.moveTo(...a)
  ctx.lineTo(...b)
  ctx.stroke()
}

function light(p, radius, opacity) {
  ctx.globalAlpha = opacity
  ctx.shadowBlur = 8
  ctx.beginPath()
  ctx.arc(...p, radius, 0, 2*Math.PI)
  ctx.fill()
  ctx.shadowBlur = 0
}

// The line reaches a joint, then the compass sweeps from that exact point
// back to it. The last frame of a stroke is the first frame of the next.
let pen, pivot, echoes
const tail = []
function outbound({ms,times,rtt}, age) {
  let step = 0, loops = 0, spin = 0
  const fade = []
  let elapsed = 0
  for (const delay of ms) {
    const travel = .28 + Math.min(delay ?? 0,240)*.0036
    step += smooth(clamp((age-elapsed)/travel,0,1))
    elapsed += travel
    // A missing hop connects the nodes without sweeping a fictitious orbit.
    if (delay == null) {
      if (age >= elapsed) loops++
      fade.push(1)
      continue
    }
    const lap = .26 + 1.32*delay/Math.max(1,times.at(-1))
    const f = smooth(clamp((age-elapsed)/lap,0,1))
    loops += f
    if (f > 0 && f < 1) spin = 360*f
    elapsed += lap
    fade.push(smooth(clamp((age-elapsed)/.84,0,1)))
  }
  // Coast at constant speed between the short run-up and run-out.
  const sinceLinks = age-elapsed
  const duration = rtt == null ? 0 : clamp(.7+traceLength/(tiles[0].s*2.8),1.55,3)
  const t = duration ? clamp(sinceLinks/duration,0,1) : 0
  const drawn = (t < .2 ? 2.5*t*t : t > .8 ? .8-2.5*(1-t)**2 : t-.1)/.8
  return {step, spin, loops, fade, drawn, sinceLinks, rest:sinceLinks-duration}
}

// Keep the previous diagram still while the pen comes home. Replacing it
// only at the centre avoids twisting all the circles into the next route.
function returning(age) {
  const {points,seconds,port,opacity} = turn
  const t = clamp(1+(phaseTime-turn.home)/seconds,0,1)
  const angle = port + shortTurn(port,routes[turn.next].shape.port)*smooth(clamp(1+age/turn.rotate,0,1))
  document.querySelector('#pointer').setAttribute('transform',`rotate(${angle})`)
  diagram.style.opacity = opacity*(1-smooth(t))
  const index = (points.length-1)*(1-t)
  const j = Math.max(0, Math.ceil(index)-1)
  return points[j].map((v,k) => mix(v,points[j+1][k],smooth(index-j)))
}

function reveal() {
  const dash = (el,f) => {
    el.style.strokeDasharray = f < 1 ? '1' : ''
    el.style.strokeDashoffset = 1-f
    el.style.visibility = f ? '' : 'hidden'
  }
  dash(trace,pen.drawn)
  arms.forEach((el,j) => {
    const line = clamp(pen.step-j,0,1)
    const orbit = clamp(pen.loops-j,0,1)
    dash(el.querySelector('.spoke'),line)
    const ring = el.querySelector('.live')
    const normal = el.querySelector('.normal')
    dash(normal,orbit)
    dash(el.querySelector('.range'),orbit)
    dash(ring,orbit)
    const base = plotted.hops[j].baseline
    const change = base ? clamp(Math.abs(plotted.ms[j]/base-1)*5,0,1) : 0
    normal.setAttribute('opacity',.27*change)
    ring.setAttribute('opacity',mix(.76,.17+.36*change,pen.fade[j]))
    el.querySelector('path.wire').style.visibility = line < 1 ? 'hidden' : ''
    el.querySelector('circle.wire').style.visibility = orbit < 1 ? 'hidden' : ''
    el.querySelector('.marks').style.opacity = clamp(orbit*3,0,1)
    el.style.visibility = line ? '' : 'hidden'
  })
  joints.forEach((el,j) => {
    el.style.visibility = pen.step >= j ? '' : 'hidden'
  })
  // One measurement can reach more than one route.
  const f = pen.spin/360
  echoes.forEach((group,j) => group.forEach(el => {
    const active = isLive() && plotted.ms[j] != null && f && pen.step === j+1
    el.setAttribute('opacity',active ? .84*Math.sin(f*Math.PI) : 0)
    if (active) el.setAttribute('r',1.6+f*clamp(tiles[3].s*.045,3,7))
  }))
}

// Bound both the visible tail and its repaint area. Clearing the whole
// high-DPI sheet on each frame is expensive, especially during a turn.
const trailLength = () => tiles[0].s*.085
function clearPen() {
  if (!tail.length) return
  const {x,y} = tiles[0]
  const [a,b] = tail.at(-1).p
  const [u,v] = pivot ?? [a,b]
  const r = trailLength()+18
  ctx.clearRect(x+Math.min(a,u)-r,y+Math.min(b,v)-r,Math.abs(a-u)+2*r,Math.abs(b-v)+2*r)
  const dial = tiles[2]
  const size = dial.s*.8+28
  ctx.clearRect(dial.x-size/2,dial.y-size/2,size,size)
}

function followRoute(age) {
  const { times, vertices, ms, shape } = plotted
  const j = Math.max(0,Math.ceil(pen.step)-1)
  const f = pen.step-j
  let tip
  pivot = null
  if (turn) {
    tip = returning(age)
    if (turn.dark) return
  } else if (!ms.length || ms[j] == null) {
    tail.length = 0
    return
  } else if (plotted.rtt != null && pen.drawn > 0 && pen.drawn < 1) {
    const p = trace.getPointAtLength(traceLength*pen.drawn)
    tip = [p.x,p.y]
  } else if (pen.step === ms.length && !pen.spin) {
    tip = vertices.at(-1)
  } else {
    const [x,y] = vertices[j]
    const angle = armAngle(shape,j,midPhase) + pen.spin
    const [dx,dy] = point(shape.radii[j]*f, angle)
    tip = [x+dx,y+dy]
    if (pen.spin) pivot = vertices[j]
  }
  ctx.save()
  ctx.translate(tiles[0].x,tiles[0].y)
  if (pivot) stroke(pivot,tip,.36,.72)
  // A short, time-based trail survives both a joint and a change of route.
  tail.push({p:tip, t:phaseTime})
  let distance = 0
  for (let i=tail.length-2; i>=0; i--) {
    const {p,t} = tail[i]
    const q = tail[i+1].p
    distance += Math.hypot(p[0]-q[0],p[1]-q[1])
    const alpha = 1 - distance/trailLength() - (phaseTime-t)/1.5
    if (alpha <= 0) {
      tail.splice(0,i+1)
      break
    }
    stroke(p,q,alpha*alpha,1.55)
  }
  light(tip,2.25,smooth(clamp(phaseTime/.35,0,1)))
  ctx.restore()

  if (age < 0 || pen.sinceLinks >= 1 || !plotted.rtt) return
  const radius = track(tiles[2].s*.402, selected)
  const angleOnDial = bearing(times[j]+ms[j]*f)
  ctx.save()
  ctx.translate(tiles[2].x, tiles[2].y)
  ctx.globalAlpha = smooth(clamp(1-pen.sinceLinks,0,1))*smooth(clamp(age*3,0,1))
  ctx.lineWidth = 1.26
  ctx.beginPath()
  ctx.arc(0,0,radius,-Math.PI/2,angleOnDial*rad)
  ctx.stroke()
  light(point(radius,angleOnDial),1.55,ctx.globalAlpha)
  ctx.restore()
}

let frame
function startPen() {
  cancelAnimationFrame(frame)
  if (reduced.matches) return
  const start = performance.now()
  let last = start, idle = 0
  function paint(timestamp) {
    const delta = clamp(timestamp-last,0,50)/1000
    last = timestamp
    frame = requestAnimationFrame(paint)
    if (writing) drawCallouts(timestamp)
    if (dialNote && (dialNote.leaving || dialNote.progress < 1)) drawDialNote(timestamp)
    if (erasing) return
    if (nodeId) {
      moveSignature(delta)
      return
    }
    const item = hover ?? pinned
    if (item || turn || pen.rest < 0) idle = 0
    if (!isLive()) {
      if (turn) arrive(turn.next)
      if (tail.length || pen.rest < 0) {
        clearPen()
        tail.length = 0
        const elapsed = -outbound(plotted,0).rest
        pen = outbound(plotted,elapsed)
        departure = phaseTime-elapsed
        reveal()
      }
      return
    }
    // Keep a finished joint still for inspection. A partly drawn route must
    // still reach it, including when returning to a previously pinned arm.
    if (!turn && pen.rest >= 0 && !item?.dial && (item?.node != null || item?.hop != null)) return
    phaseTime += delta
    if (turn && phaseTime >= departure) arrive(turn.next)
    const age = phaseTime-departure
    if (!turn) {
      pen = outbound(plotted,age)
      if (pen.rest <= delta) reveal()
      if (pen.sinceLinks >= 0 && pen.sinceLinks < delta && item?.dial === 'history') recall(item)
      // Once the outline closes, the end of the chain carries the light.
      if (plotted.rtt != null && pen.rest > 0) pose(midPhase + 1.6*(1-Math.cos(pen.rest*.3)))
    }
    clearPen()
    followRoute(age)
    if (!turn && pen.rest >= 0 && !item) idle += delta
    if (idle >= 9.5 && routes.length > 1) requestRoute((selected+1) % routes.length)
  }
  frame = requestAnimationFrame(paint)
}

// Only the point under inspection gets a reading. A node opens its own sheet.
function inspect(target, event) {
  if (event.pointerType === 'touch') {
    // Short hops can leave only a few pixels between neighbouring joints.
    // Prefer the closest visible joint, even where hit circles overlap.
    let distance = 14
    const points = nodeId ? '#detail [data-switch] .hit' : '#topology:not([aria-hidden]) .joint .hit'
    for (const hit of sheet.querySelectorAll(points)) {
      const rect = hit.getBoundingClientRect()
      const d = Math.hypot(event.clientX-rect.x-rect.width/2,event.clientY-rect.y-rect.height/2)
      if (d < distance && getComputedStyle(hit).visibility === 'visible') {
        target = hit
        distance = d
      }
    }
  }
  const item = readingAt(target,event)
  if (item) {
    item.tile = Number(target.closest('[data-tile]')?.dataset.tile || 0)
    item.target = target
    item.cursor = {clientX:event.clientX,clientY:event.clientY}
  }
  return item
}

function insideDial({clientX,clientY}) {
  const {left,top} = sheet.getBoundingClientRect()
  return tiles.slice(0,6).some(({x,y,s})=>Math.hypot(clientX-left-x,clientY-top-y) < s*.45)
}

function trafficReading(dx,dy) {
  const r = tiles[1].s*.4
  const rows = getHostDial(nodeId)?.points
  if (Math.hypot(dx,dy) < r*.58 || !rows?.length) return {inside:true}
  const angle = (Math.atan2(dy,dx)/rad+450)%360
  const distance = row => Math.abs(shortTurn(angle,localMinute(row.t)/4))
  const {v,t} = rows.reduce((a,b)=>distance(a)<=distance(b) ? a : b)
  const a = localMinute(t)/4-90
  const above = new Date(t+28800000).toISOString().slice(5,10)+'  '+time(localMinute(t))
  const below = v?.down == null && v?.up == null ? 'No data' : '↓ '+byteRate(v.down)+'   ↑ '+byteRate(v.up)
  const mark = path(line(point(.56*r,a),point(1.02*r,a)),.85,.78)
  return {name:above+' · '+below,dial:'network',above,below,mark}
}

function resourceReading(index) {
  const node = nodeById.get(nodeId)
  const {cores,ramUsed,memoryGiB,diskUsed,diskGiB} = node.reading || {}
  const [used,total] = [[],[ramUsed,memoryGiB],[diskUsed,diskGiB],[node.usedGiB,node.quotaGiB]][index]
  const amount = n => Number(n.toFixed(n < 10 ? 2 : 1))
  if (!index) return cores ? {name:cores+(cores===1 ? ' core' : ' cores')} : {inside:true}
  if (used == null) return {inside:true}
  return {name:resourceNames[index]+'  '+amount(used)+(total ? ' / '+amount(total) : '')+' GiB'}
}

function readingAt(target,event) {
  if (nodeId) {
    const control = target.closest('[data-switch], [data-reading]')
    if (control?.hasAttribute('data-link-dial')) return linkDialReading(control,event)
    const {left,top} = sheet.getBoundingClientRect()
    if (control?.closest('[data-panel="network"]')) {
      return trafficReading(event.clientX-left-tiles[1].x,event.clientY-top-tiles[1].y)
    }
    const resource = control?.querySelector('[id^="resource"]')
    if (resource) return resourceReading(+resource.id.slice(-1))
    if (control) return {control,name:control.getAttribute('aria-label'), switchTo:control.dataset.switch,
      above:control.dataset.above, below:control.dataset.below,
      anchor:control.closest('[data-panel="core"] [data-switch]')}
    if (target.dataset.dial === 'days') {
      return dayReading(event.clientX-left-tiles[4].x,event.clientY-top-tiles[4].y)
    }
    return insideDial(event) ? {inside:true} : null
  }
  const el = target.closest('[data-route], [data-dial]')
  if (!el) return null
  const { route, node, hop, dial } = el.dataset
  if (route != null) {
    const i = Number(route)
    if (hop != null) return { route: i, hop: +hop, name: linkName(i, +hop) }
    if (node != null) return {route:i, node:+node, name:nodeName(i,+node), anchor:el}
    if (el.closest('#compare')) {
      const {baseline,rtt} = routes[i]
      const above = baseline != null ? 'Base '+latency(baseline) : rtt != null ? 'No baseline' : ''
      const d = rtt != null && baseline != null ? +(rtt-baseline).toFixed(1) : null
      const below = rtt == null ? 'No sample' : d == null ? '' : 'Δ '+(d > 0 ? '+' : '')+latency(d)
      return {route:i,dial:'compare',name:routeName(i),above,below}
    }
    return { route: i, name: routeName(i) }
  }
  const { x,y,s } = tiles[dial === 'history' ? 1 : dial === 'probes' ? 3 : dial === 'renew' ? 5 : 4]
  const rect = sheet.getBoundingClientRect()
  const dx = event.clientX-rect.left-x, dy = event.clientY-rect.top-y
  if (dial === 'probes') return probeReading(dx,dy,s)
  if (dial === 'renew') return renewalReading(dx,dy)
  const angle = (Math.atan2(dy,dx)/rad+450)%360
  if (dial === 'hour') {
    const ago = (60-Math.round(angle/6))%60
    const v = minuteReading(s*.401,ago)
    const mark = v ? circle(3,.96,.85,'class="hollow"',v.low) :
      path(line(point(.21*s,angle-90),point(.37*s,angle-90)),.6,.8)
    const row = getHour(routes[selected])?.points[59-ago]
    const center = time(row ? localMinute(row.t) : (now-ago+1440)%1440)
    return { name: center+'   '+rangeLabel(row), mark, dial, center, minute:row ? localMinute(row.t) : now-ago,
      above:v ? 'P50 '+latency(v.p50) : rangeLabel(row), below:v ? 'P95 '+latency(v.p95) : '' }
  }
  const distance = Math.hypot(dx,dy)
  if (distance < .06*s || !routes[selected].hops.length) return {inside:true}
  const index = (Math.round((angle*4-readings[0].t)/10)+144)%144
  const {t,bands,samples} = readings[index]
  const offsets = bands.map((b,j) => b ?
    Math.max(0, Math.hypot(...b.low)-distance, distance-Math.hypot(...b.high)) :
    Math.abs(s*.4*dayTrack(j)-distance))
  const band = offsets.indexOf(Math.min(...offsets))
  const value = bands[band]
  const row = samples[band]
  const stamp = row ? localMinute(row.t) : t
  const a = stamp/4-90
  const mark = path(line(point(.13*s,a), point(.41*s,a)), .84, .72) +
    (value ? circle(4,.96,.94,'class="hollow"',value.low) : '')
  return { name: time(stamp)+'   '+rangeLabel(row), mark, route:selected, hop:band, dial, value }
}

// Scrubbing a day projects just that hop's past interval onto its compass.
// The current joints and the rest of the drawing stay in place.
function recall(item) {
  const {scale} = routes[selected].shape
  arms.forEach((arm,j) => {
    const inspecting = !turn && pen.sinceLinks >= 0 && item?.dial === 'history' && j === item.hop
    const v = inspecting && item.value
    const range = arm.querySelector('.range')
    arm.classList.toggle('missing',inspecting && !v)
    const max = tiles[0].s*.38 - Math.hypot(...plotted.vertices[j])
    const low = v && Math.min(max,v.p50*scale)
    const high = v && Math.min(max,v.p95*scale)
    arm.querySelector('.live').style.r = v ? low+'px' : ''
    range.style.r = v ? (low+high)*.5+'px' : ''
    range.style.strokeWidth = v ? (high-low)+'px' : ''
  })
}

// Epicycle's node labels use a small circle, a leader and two lines of type.
// Keep them on a separate layer so erasing a reading never erases the pen.
const callouts = new Map()
let writing = false

function nodeCallout(item,now) {
  const id = nodeId ? item.switchTo : routes[item.route].nodes[item.node]
  const name = nodeTitle(id)
  const {x,y,s} = tiles[0]
  const hit = item.anchor.querySelector('.hit')
  const p = new DOMPoint(hit.cx.baseVal.value,hit.cy.baseVal.value).matrixTransform(hit.getCTM())
  const r = s*.43
  const size = clamp(r/340,.7,1.12)
  const face = getComputedStyle(sheet).fontFamily
  const titleFont = `400 ${12*size}px ${face}`
  const dataFont = `300 ${10*size}px ${face}`

  let angle = Math.atan2(p.y-y,p.x-x)/rad
  if (!nodeId) {
    // The overview's joints are inside the dial. Alternate sides of the
    // chain and lead out to the empty corners, clear of the flower.
    if (item.node === 0) angle = portAngle(item.route)+180
    if (item.node > 0 && item.node < plotted.hops.length) {
      const pts = plotted.vertices
      const [a,b] = pts[item.node-1], [c,d] = pts[item.node+1]
      angle = Math.atan2(b-d,a-c)/rad + (item.node%2 ? -90 : 90)
    }
    angle = (Math.cos(angle*rad) < 0 ? 120 : 60) * (Math.sin(angle*rad) < 0 ? -1 : 1)
  }
  const stats = nodeReadings(id)
  labels.font = dataFont
  const statsWidth = labels.measureText(stats).width
  labels.font = titleFont
  const width = Math.max(statsWidth,labels.measureText(name).width)
  const [dx,dy] = point(1.16*r,angle)
  let side = dx >= 0 ? 1 : -1
  const room = (side > 0 ? sheet.clientWidth-x : x)-width-14
  // If a full reading would slide back over the ticks, aim for the corner
  // instead. Reserve the top right for the paper-mode button.
  const tight = room < .16*s
  const offset = clamp(room,0,Math.abs(dx))
  let endX = x+side*offset
  let endY = y+Math.sign(dy)*Math.sqrt((1.16*r)**2-offset**2)
  if (tight) {
    if (dy < 0) {
      endY = Math.max(15,y-s*.5-5)
      const edge = side > 0 ? sheet.clientWidth-(endY < 48 ? 38 : 8) : 8
      if (Math.abs(p.x-x) > s*.23) {
        endX = edge+side*6
        side *= -1
      } else {
        endX = edge-side*(width+6)
      }
    } else {
      endX = x+side*s*.26
      endY = y+s*.5-(s < 355 ? 5 : 13)
    }
  }
  endY = clamp(endY,15,sheet.clientHeight-17)
  const start = Math.atan2(endY-p.y,endX-p.x)
  const gap = Math.max(10,r*.03)
  const x0 = p.x+gap*Math.cos(start), y0 = p.y+gap*Math.sin(start)
  // Measure each full line before writing its first letter.
  function row(text,font,offset,alpha) {
    labels.font = font
    if (labels.measureText(text).width > sheet.clientWidth-16) {
      const chars = [...text]
      while (chars.length && labels.measureText(chars.join('')+'…').width > sheet.clientWidth-16) chars.pop()
      text = chars.join('')+'…'
    }
    const width = labels.measureText(text).width
    const left = endX + (side > 0 ? 6 : -6-width)
    return {chars:[...text],font,x:clamp(left,8,sheet.clientWidth-8-width),y:endY+offset,alpha}
  }
  // Entry times in the reference are scaled by .45 and durations by .8.
  const strokes = [[0,350],[150,250],[350,300],[500,350]].map(([at,duration]) => ({
    start:now+at*.45, duration:duration*.8, delayOut:(500-at)*.14, from:0, progress:0
  }))
  return {p,start,x0,y0,endX,endY,strokes,leaving:false,overTitle:tight && endY+9 > y-.5*s && dy < 0,
    title:row(name,titleFont,-7,.95), stats:row(stats,dataFont,9,.7)}
}

function showCallout(item) {
  const now = performance.now()
  if (reduced.matches) callouts.clear()
  for (const [anchor,c] of callouts) {
    const leaving = anchor !== item?.anchor
    if (c.leaving === leaving) continue
    c.leaving = leaving
    // Reverse in place, including a quick return to the same point.
    for (const stroke of c.strokes) {
      stroke.from = stroke.progress
      stroke.start = now+(leaving ? stroke.delayOut : 0)
    }
  }
  if (item?.anchor && !callouts.has(item.anchor)) {
    callouts.set(item.anchor,nodeCallout(item,now))
  }
  const heading = sheet.querySelector('#brand, #identity')
  const active = callouts.get(item?.anchor)
  heading.parentElement.classList.toggle('covered',!!active?.overTitle)
  const {x,y} = tiles[0]
  const corner = active && (active.endY > y ? 2 : 0) + (active.endX > x ? 1 : 0)
  sheet.querySelectorAll('#corners > g').forEach((el,i) => el.classList.toggle('covered',i === corner))
  drawCallouts(now)
}

function drawCallouts(now) {
  writing = false
  labels.clearRect(0,0,labels.canvas.width,labels.canvas.height)
  for (const [anchor,c] of callouts) {
    const [ring,line,name,stats] = c.strokes.map(stroke => {
      if (reduced.matches) return 1
      const step = Math.max(0,now-stroke.start)/stroke.duration
      const t = clamp(stroke.from+(c.leaving ? -step : step),0,1)
      stroke.progress = t
      return penEase(t)
    })
    if (c.leaving && !ring) {
      callouts.delete(anchor)
      continue
    }
    const {p,start,x0,y0,endX,endY} = c
    labels.globalAlpha = .75
    labels.lineWidth = .7
    labels.beginPath()
    labels.arc(p.x,p.y,9,start+Math.PI,start+Math.PI+2*Math.PI*ring)
    labels.stroke()
    labels.globalAlpha = .45
    labels.lineWidth = .6
    labels.beginPath()
    labels.moveTo(x0,y0)
    labels.lineTo(mix(x0,endX,line),mix(y0,endY,line))
    labels.stroke()
    function write({chars,font,x,y,alpha},fraction) {
      if (!fraction) return
      labels.font = font
      labels.globalAlpha = alpha
      labels.fillText(chars.slice(0,Math.ceil(chars.length*fraction)).join(''),x,y)
    }
    write(c.title,name)
    write(c.stats,stats)
    if (c.leaving || stats < 1) writing = true
  }
}

// Keep the lettering centred on its own dial while it is written or erased.
let dialNote = null
function drawDialNote(timestamp) {
  const c = dialNote
  const step = reduced.matches ? 1 : Math.max(0,timestamp-c.start)/240
  c.progress = clamp(c.from + (c.leaving ? -step : step),0,1)
  if (c.leaving && !c.progress) {
    c.note.replaceChildren()
    c.owner.classList.remove('inspecting')
    if (!erasing) sheet.querySelector('#current').style.visibility = ''
    dialNote = null
    return
  }
  for (const row of c.rows) showLetters(row,c.progress)
  for (const stroke of c.marks) stroke.style.strokeDashoffset = 1-penEase(c.progress)
}

function showReading(item) {
  const note = document.querySelector('#note')
  const main = item && !item.tile && !item.anchor
  if (dialNote && !item) {
    if (dialNote.leaving) return
    dialNote.leaving = true
    dialNote.from = dialNote.progress
    dialNote.start = performance.now()
    drawDialNote(dialNote.start)
    return
  }
  sheet.querySelector('#current').style.visibility = main ? 'hidden' : ''
  if (dialNote) dialNote.owner.classList.remove('inspecting')
  if (!item?.tile) {
    if (!main) {
      dialNote = null
      note.replaceChildren()
      return
    }
    const { x,y,s } = tiles[0]
    const size = Math.min(s*.04, clamp(s*.014, 11, 13))
    note.innerHTML = group(x,y,curved('caption',item.name,s*.466,90,size,size*.06,.88))
    return writeNote(note,item)
  }
  const {x,y,s} = tiles[item.tile]
  const above = item.above || '', below = item.below || (above ? '' : item.name)
  const font = Math.max(7, (s < 150 ? 8.5 : 9.5)*clamp(tiles[0].s*.43/340,.7,1.12))
  // Leave half a letter outside the rim. Each arc spans 140°, and a
  // JetBrains Mono character including tracking occupies .66 em.
  const calendar = item.dial === 'days' || item.tile === 5
  const radius = Math.max(s*.455,s*.405+font*(calendar ? .72 : .55))
  const letters = Math.max(above.length,below.length) + (item.dial === 'renew' ? 1 : 0)
  const fit = 136*rad*radius/(.66*letters)
  const size = calendar ? Math.min(font,fit) : Math.max(7,Math.min(font,fit))
  const row = (id,text,mid) => text ? curved(id,text,radius,mid,size,size*.06,.85) : ''
  let body = row('above',above,-90) + row('below',below,90)
  if (item.center) body += `<text class="time" font-size="${size}" opacity=".85">${item.center}</text>`
  let marks = item.mark ? group(x,y,item.mark) : ''
  if (item.dial === 'hour') {
    const day = tiles[1], r = day.s*.4
    const a = item.minute/4-90
    marks += group(day.x,day.y,path(line(point(r*.74,a),point(r*.99,a)),.86,.82) +
      dot(point(r*.99,a),1.65))
  }
  // A jump across the dial lifts the old needle and draws the next one.
  // Adjacent readings still follow the pointer without a trail of ghosts.
  const angle = item.cursor && Math.atan2(item.cursor.clientY-y,item.cursor.clientX-x)/rad
  const lift = marks && !reduced.matches && dialNote?.progress === 1 &&
    dialNote.owner.dataset.tile === String(item.tile) && Math.abs(shortTurn(dialNote.angle,angle)) > 24
  const previous = lift && note.querySelector('.marker')
  note.innerHTML = '<g class="marker">'+marks+'</g>'+group(x,y,body,s < 12*font ? 'class="compact"' : '')
  writeNote(note,item)
  dialNote.angle = angle
  if (previous) {
    const timing = {duration:180,easing:'ease-in-out'}
    previous.removeAttribute('class')
    note.prepend(previous)
    for (const stroke of previous.querySelectorAll('path,circle')) stroke.animate({strokeDashoffset:1},timing)
    previous.animate({opacity:0},timing).onfinish = ()=>previous.remove()
    for (const stroke of dialNote.marks) stroke.animate({strokeDashoffset:[1,0]},timing)
  }
}

function writeNote(note,item) {
  const owner = sheet.querySelector(`[data-tile="${item.tile || 0}"]`)
  owner.classList.add('inspecting')
  // Scrubbing to the next minute updates the numbers without restarting the pen.
  const source = item.tile ? owner : item.control || `${item.route}/${item.hop}`
  if (dialNote?.source !== source || dialNote.leaving) {
    const from = dialNote?.source === source ? dialNote.progress : 0
    dialNote = {note, owner, source, from, start:performance.now()}
  }
  dialNote.marks = note.querySelectorAll('.marker path, .marker circle')
  for (const stroke of dialNote.marks) {
    stroke.setAttribute('pathLength',1)
    stroke.style.strokeDasharray = '1'
  }
  dialNote.rows = Array.from(note.querySelectorAll('textPath, .time'),splitLine)
  drawDialNote(performance.now())
}

// Update the values in place. Snapshot refreshes do not restart the drawing,
// lose the highlighted route or move a joint out from under the pointer.
function refreshReadings(historyChanged) {
  if (!routes.length || erasing) return
  const item = hover ?? pinned
  if (nodeId) {
    refreshNode(nodeId)
    writeCorners()
  } else if (historyChanged) {
    drawRouteHistory()
  } else {
    calibrate()
    const r = tiles[2].s*.402
    for (let i=0;i<4;i++) setLabel(sheet.querySelector('#ms'+i+' + text textPath'),String(period*i/4))
    sheet.querySelectorAll('#compare .channel').forEach((el,i)=>{
      const route = routes[i], a = bearing(route.rtt), b = bearing(route.baseline)
      const radius = track(r,i)
      const port = sheet.querySelector(`.port[data-route="${i}"]`)
      port.querySelector('.chord').setAttribute('d',chord(tiles[0].s*.424*.892,i))
      for (const target of [el,port]) target.setAttribute('aria-label',routeName(i))
      el.querySelector('.chord').setAttribute('d',route.rtt == null ? '' : arc(radius,-90,a))
      el.querySelector('.handoff').setAttribute('d',route.baseline == null ? '' :
        line(point(radius-2.7,b),point(radius+2.7,b)))
      const tip = el.querySelector('.solid')
      const [x,y] = point(radius,a)
      tip.setAttribute('cx',x)
      tip.setAttribute('cy',y)
      tip.setAttribute('opacity',route.rtt == null ? 0 : 1)
    })
    updateRenewals()
    updateProbes()
    if (!turn && !item?.anchor && (reduced.matches || !isLive() || pen.rest >= 0)) {
      const rest = Number.isFinite(pen.rest) ? Math.max(0,pen.rest) : 0
      geometry()
      // Preserve the resting motion if the latest round changes the total
      // stroke length or makes a previously incomplete path measurable.
      const duration = -outbound(plotted,0).rest
      pen = outbound(plotted,duration+rest)
      if (!reduced.matches) departure = phaseTime-duration-rest
      if (plotted.rtt != null && !reduced.matches) pose(midPhase + 1.6*(1-Math.cos(rest*.3)))
      reveal()
    }
    const {text} = routeCaption(tiles[0].s)
    setLabel(sheet.querySelector('#current').lastElementChild.querySelector('textPath'),text)
  }
  if (item?.anchor) {
    const old = callouts.get(item.anchor)
    if (old) {
      const fresh = nodeCallout(item,performance.now())
      fresh.strokes = old.strokes
      callouts.set(item.anchor,fresh)
    }
  } else if (!nodeId && item?.hop != null && !item.dial) {
    // The SVG arm may have been reused by the temporarily previewed route.
    item.name = linkName(item.route,item.hop)
  } else if (item?.target?.isConnected) {
    const reading = readingAt(item.target,item.cursor)
    if (reading?.inside) {
      if (hover === item) hover = null
      else pinned = null
    } else Object.assign(item,reading)
  } else if (item?.route != null && item.hop == null) {
    item.name = routeName(item.route)
  }
  highlight()
}

function highlight() {
  if (erasing || !routes.length) return
  const item = hover ?? pinned
  const next = hover?.dial === 'probes' ? pinned?.route : item?.route ?? pinned?.route
  if (!nodeId && next != null && next !== (turn?.next ?? selected)) requestRoute(next)
  const caption = !nodeId && !item?.tile && item?.route === selected && item.hop == null && item.node == null
  showReading((turn && item?.dial !== 'probes') || caption ? null : item)
  if (item?.anchor || callouts.size) showCallout(item)
  if (nodeId) return
  recall(turn ? null : item)
  const hop = turn ? -1 : item?.hop ?? -1
  const active = turn ? null : item?.route
  const shared = hop >= 0 && routes[active].hops[hop]
  sheet.querySelectorAll('.channel').forEach(el => {
    const route = +el.dataset.route
    el.classList.toggle('current', route === selected)
    if (!routes[route]) return
    const match = shared ? (el.dataset.hop == null ? routes[route].hops.includes(shared) :
      routes[route].hops[el.dataset.hop] === shared) : route === active
    el.classList.toggle('selected', match)
    el.classList.toggle('muted', active != null && !match)
  })
  sheet.querySelectorAll('.series').forEach(el => {
    el.classList.toggle('muted', active === selected && hop >= 0 && +el.dataset.band !== hop)
    el.classList.toggle('selected', active === selected && +el.dataset.band === hop)
  })
}

// Reserve room for the latency even when a carrier has a long name.
function routeCaption(s) {
  const size = s < 450 ? clamp(s*.028,9,11) : clamp(s*.014,11,13)
  const spacing = size*(s < 450 ? .09 : .2)
  const suffix = ' · '+latency(routes[selected].rtt)
  const remaining = s*.466 - suffix.length*(size*.61+spacing)/(140*rad)
  const text = fitLabel(routes[selected].name,remaining,size,spacing)+suffix
  return {text,size,spacing}
}

function destination(s) {
  const {text,size,spacing} = routeCaption(s)
  return curved('summary'+selected,text,s*.466,90,size,spacing,.78)
}

function exchange(id, drawing) {
  const host = document.getElementById(id)
  const old = host.lastElementChild
  if (reduced.matches) host.replaceChildren()
  host.insertAdjacentHTML('beforeend','<g>'+drawing+'</g>')
  if (old && !reduced.matches) {
    old.style.pointerEvents = 'none'
    if (id === 'current') {
      const line = lettering.get(old.querySelector('textPath'))
      if (!line) return old.remove()
      eraseLine(line)
      line.outgoing = old
      const next = host.lastElementChild.querySelector('textPath')
      printLine(next,line.duration*line.progress,Math.max(.3,[...next.textContent].length*.025))
      return
    }
    const timing = {duration: 640, easing: 'ease-in-out'}
    old.animate({opacity:[1,0]}, timing).onfinish = () => old.remove()
    host.lastElementChild.animate({opacity:[0,1]}, timing)
  }
}

// During the return, the current diagram, readings and caption still belong
// to the old route. A second request redirects the pointer without rewinding it.
function requestRoute(next) {
  if (reduced.matches || !isLive()) return arrive(next)
  const port = sheet.querySelector('#pointer').transform.baseVal[0].angle
  if (turn) {
    // A late redirect can take a little longer to turn the pointer. The
    // returning pen keeps its own deadline so it never retraces backwards.
    const rotate = Math.max(.24,departure-phaseTime)
    Object.assign(turn,{next,port,rotate})
    departure = phaseTime+rotate
  } else {
    const tip = tail.at(-1)?.p ?? [0,0]
    const along = tail.length && pen.step > 0 && (pen.drawn === 0 || pen.drawn === 1)
    const points = along ? plotted.vertices.slice(0,Math.ceil(pen.step)) : [[0,0]]
    points.push(tip)
    const seconds = .43+.13*(points.length-1)
    turn = {points,port,next,opacity:1,seconds,rotate:seconds,dark:!tail.length,home:phaseTime+seconds}
    diagram.setAttribute('aria-hidden','true')
    departure = turn.home
    sheet.querySelectorAll('.echo').forEach(el=>el.setAttribute('opacity',0))
  }
  loadDials()
}

function arrive(index) {
  selected = index
  turn = null
  plot()
  highlight()
}

function drawRouteHistory(opening = false) {
  const route = routes[selected]
  const day = route.hops.some(h=>getDial(h))
  const hour = !!getHour(route)
  for (const [id,available,draw,s] of [['contours',day,contours,tiles[1].s],['hour',hour,lastHour,tiles[4].s]]) {
    const host = sheet.querySelector('#'+id)
    const entering = available && host.dataset.route !== route.key
    if (available) host.dataset.route = route.key
    else delete host.dataset.route
    // Keep the sweep as an eraser even after a minute rolls over.
    exchange(id,draw(s))
    if (!opening && available && !reduced.matches) {
      const strokes = host.lastElementChild.getAnimations({subtree:true}).filter(a=>a.animationName)
      if (!entering) {
        for (const a of strokes) a.finish()
        continue
      }
      // Cached readings wait for the compass. Late readings take a shorter turn.
      const rim = host.closest('[data-tile]').querySelector('circle.draw').getAnimations()
        .find(a=>a.animationName === 'trace')
      const {delay,duration} = rim.effect.getTiming()
      const wait = Math.max(0,delay+duration*.66-rim.currentTime)
      const pace = wait ? .9 : .55
      const start = Math.min(...strokes.map(a=>a.effect.getTiming().delay))
      for (const {effect} of strokes) {
        const timing = effect.getTiming()
        effect.updateTiming({delay:wait+(timing.delay-start)*pace,duration:timing.duration*pace})
      }
    }
  }
}

function plot(initial = false, lead = 0) {
  const route = routes[selected]
  sheet.querySelectorAll('.echo').forEach(el => el.setAttribute('opacity',0))
  echoes = route.hops.map(hop => {
    const matches = []
    routes.forEach(({hops},i) => {
      const j = hops.indexOf(hop)
      if (j < 0) return
      matches.push(sheet.querySelector(`#probes [data-route="${i}"][data-hop="${j}"] .echo`))
      if (i !== selected) matches.push(sheet.querySelector(`.port[data-route="${i}"] .echo`))
    })
    return matches
  })
  if (initial) {
    updateProbes()
    diagram = sheet.querySelector('#topology')
    arms = diagram.querySelectorAll('.arm')
    joints = diagram.querySelectorAll('.joint')
    trace = diagram.querySelector('.trace')
    phaseTime = 0
    turn = null
    tail.length = 0
  }
  departure = initial ? openingDelay-lead : phaseTime
  geometry()
  pen = outbound(route, reduced.matches || !isLive() ? Infinity : phaseTime-departure)
  reveal()
  if (!initial) {
    const grid = sheet.querySelector('#dayGrid')
    if (grid.childElementCount !== route.hops.length) grid.innerHTML = dayGrid(tiles[1].s*.4)
    loadDials()
    updateShell()
  }
  const caption = destination(tiles[0].s)
  exchange('current', typeset(caption,3.4,.025))
  drawRouteHistory(initial)
}

function choose(item) {
  if (erasing) return
  if (item?.node != null) return navigate(routes[item.route].nodes[item.node])
  if (item?.switchTo) return navigate(item.switchTo === nodeId ? '' : item.switchTo)
  if (nodeId && !item) return navigate('')
  if (item?.inside) item = null
  pinned = pinned?.name === item?.name && pinned?.tile === item?.tile ? null : item
  hover = null
  highlight()
}

function ink() {
  ctx.fillStyle = ctx.strokeStyle = ctx.shadowColor = getComputedStyle(sheet).color
  ctx.lineCap = labels.lineCap = 'round'
  labels.fillStyle = labels.strokeStyle = ctx.fillStyle
  labels.textBaseline = 'middle'
  if (callouts.size) drawCallouts(performance.now())
}

function addressNode() {
  const id = requestedNode()
  return nodeById.has(id) ? id : ''
}

let nodeId = ''
let chosen = null
function selectRoute(index) {
  if (!routes[index]) return
  const item = {route:index,name:routeName(index),tile:0}
  if (nodeId || erasing) {
    chosen = item
    if (nodeId) navigate('')
  } else {
    hover = null
    pinned = item
    highlight()
    updateShell()
  }
}

let erasing, visibleNode, savedRoute

// The paper and its decorative circles stay in motion across every transition.
function drawInOrder() {
  const dials = sheet.querySelector('#overview, #detail').children
  Array.from(dials).forEach((dial,i) => {
    const start = i*135
    printLabels(dial,true,start/1000)
    const strokes = dial.getAnimations({subtree:true}).filter(a =>
      ['trace','compass','appear','sprout'].includes(a.animationName))
    const first = Math.min(...strokes.map(a => a.effect.getTiming().delay))
    for (const {effect} of strokes) {
      const {delay,duration} = effect.getTiming()
      effect.updateTiming({delay:start+(delay-first)*.63,duration:duration*.78})
    }
  })
}

// The lower left corner describes the actual sum traced by this path.
function siteCorners() {
  return [
    'φ = (1 + √5) / 2',
    'sₖ₊₁ = sₖ / φ',
    'T = Σ Δtₖ',
    'Σ sₖ² = φ · s₀²'
  ]
}

// Lay out the complete arc before revealing its letters so the first one stays put.
function writeCorners(switching = false) {
  const s = tiles[0].s, r = s*.43
  // The main caption and formulas can share an angle on a narrow sheet.
  const radius = Math.max(r*1.14,s*.466+Math.min(s*.064,19)), size = 10*clamp(r/340,.7,1.12)
  const limit = Math.floor(radius*.95/(size*.76))
  const words = nodeId ? nodeCorners(nodeById.get(nodeId),limit) : siteCorners()
  const corners = sheet.querySelector('#corners')
  const mid = [-135,-45,135,45]
  words.forEach((word,i) => {
    const row = corners.children[i]
    const letters = [...(word || '')]
    const formula = !nodeId || i === 3
    // Tighten tracking on small screens rather than dropping part of an equation.
    let spacing = size*.16
    if (letters.length > limit) {
      if (formula) spacing = Math.max(0,radius*.95/letters.length-size*.6)
      else letters.splice(limit-1,letters.length,'…')
    }
    const text = letters.join('')
    const current = row.querySelector('textPath')
    if (current?.textContent === text && (reduced.matches || lettering.has(current))) return
    const start = (nodeId ? 2.6 : 3.85)+i*.2
    const at = row.childElementCount ? 0 : start*(switching ? .45 : 1)
    const duration = Math.max(nodeId ? .3 : .4,letters.length*.03)*(switching ? .8 : 1)
    row.innerHTML = curved('corner'+i,text,radius,mid[i],size,spacing,formula ? .28 : .42)
    printLine(row.querySelector('textPath'),at,duration)
  })
}

function mountScene(switching = false, reuse = false) {
  const scene = sheet.querySelector('#scene')
  scene.removeAttribute('aria-busy')
  visibleNode = nodeId
  pinned = !nodeId ? chosen : null
  if (pinned) selected = pinned.route
  if (reuse) {
    scene.querySelector('#note').replaceChildren()
    scene.querySelector('.inspecting')?.classList.remove('inspecting')
    scene.querySelector('#current').style.visibility = ''
  }
  chosen = hover = dialNote = null
  callouts.clear()
  drawCallouts(performance.now())
  calibrate()
  const title = nodeId ? nodeTitle(nodeId) : 'Routes and latency'
  document.title = nodeId ? title+' · EPICYCLE' : 'EPICYCLE'
  sheet.setAttribute('aria-label',title)
  if (switching && !reuse) drawFrames(!!nodeId)
  const lead = nodeId ? 0 : switching ? openingDelay-.54 : Math.min(openingDelay,(performance.now()-paperStart)/1000)
  if (nodeId) {
    turn = null
    if (!reuse) fillNode(nodeId)
    refreshNode(nodeId)
  } else {
    signature = null
    instrumentTweens.clear()
    scene.querySelector('#ports').innerHTML = bezel(tiles[0].s*.424*.892)
    scene.querySelector('#dayGrid').innerHTML = dayGrid(tiles[1].s*.4)
    scene.querySelector('#tracks').innerHTML = compare(tiles[2].s)
    scene.querySelector('#samples').innerHTML = probes(tiles[3].s)
    updateRenewals()
    scene.querySelector('#overview').style.setProperty('--opening-lead',(switching ? 0 : lead)+'s')
    plot(true,lead)
    highlight()
  }
  writeCorners(switching)
  if (reuse) printLabels(scene,true,-.78)
  else if (switching && !reduced.matches) drawInOrder()
  else printLabels(scene,false,-lead)
  updateShell()
  loadDials()
}

// The paper never stops. Each layer of ink can change direction independently:
// going from A towards B and then home keeps erasing A while its frame follows.
function inkLayer(el) {
  if (!visibleNode) return 'frame'
  if (el.closest('.host-bands,.flow')) return 'resources'
  if (el.closest('.seal,.seed-bed,.net-history,.neighbours,.dates,.elapsed,.selected-node,.link-bands,#corners') ||
      el.matches('.speed,[href="#identity"],[href="#uptime"],[href="#rates"],[href="#pingTop"],[href="#ping"],[href="#processCount"],[href="#term"]')) return 'content'
  return 'frame'
}

function retract(scene,layer) {
  const frame = layer === 'frame'
  const belongs = el => inkLayer(el) === layer
  const animations = [], words = []
  const paused = scene.getAnimations({subtree:true}).filter(a =>
    a.animationName && a.animationName !== 'turn' && a.playState === 'running' && belongs(a.effect.target))
  for (const a of paused) a.pause()

  // Read all offsets before scheduling any erasers, including half-drawn lines.
  const strokes = [...scene.querySelectorAll('.draw,.trace,.orbit,.spoke')].filter(belongs).map(el=>({
    el,offset:getComputedStyle(el).strokeDashoffset,
    at:el.getAnimations().find(a=>a.animationName==='trace')?.effect.getTiming().delay ?? 900
  }))
  const last = Math.max(1,...strokes.map(s=>s.at))
  const delay = at => frame ? clamp(345*(1-at/last),0,345) : 0
  for (const {el,offset,at} of strokes) {
    const history = el.closest('#contours,#hour,.net-history,.neighbours')
    const wait = history ? 0 : el.matches('.signature') ? 55 : delay(at)
    animations.push(el.animate({strokeDasharray:['1','1'],strokeDashoffset:[offset,'1px']},
      {delay:wait,duration:frame ? 350 : 325,easing:'ease-in-out',fill:'forwards'}))
  }
  const fade = '.appear,.compass,.solid:not(.seeds),.hollow,.marks,.nib,.joint text,.day'
  for (const el of scene.querySelectorAll(fade)) {
    if (!belongs(el) || el.parentElement.closest('.day,.appear,.nib')) continue
    let wait = frame ? 85 : 0
    if (el.matches('.day')) {
      const days = el.parentElement.children
      wait = 170*(1-Array.prototype.indexOf.call(days,el)/days.length)
    }
    animations.push(el.animate({opacity:0},{delay:wait,duration:190,fill:'forwards'}))
  }
  const seeds = scene.querySelector('.seeds')
  if (seeds?.childElementCount && belongs(seeds)) animations.push(retractSeeds(seeds))
  if (!visibleNode) animations.push(canvas.animate({opacity:0},{duration:165,fill:'forwards'}))
  for (const [el,line] of lettering) {
    if (!el.isConnected || line.outgoing || !belongs(el)) continue
    words.push([el,line])
    eraseLine(line,delay(line.at*1000)/1000)
  }
  const clock = scene.animate({},{duration:frame ? 535 : 395,fill:'both'})
  clock.onfinish = finishTransition
  return {out:true,clock,animations,paused,words}
}

function directLayer(layer,out) {
  const {scene,layers} = erasing
  const part = layers.get(layer)
  if (!part) {
    if (out) layers.set(layer,retract(scene,layer))
    return
  }
  if (part.out === out) return
  part.out = out
  for (const a of [part.clock,...part.animations]) {
    // play() auto-rewinds at either endpoint. Reverse from the actual pen position.
    a.currentTime = clamp(a.currentTime || 0,.001,a.effect.getComputedTiming().endTime-.001)
    a.playbackRate = out ? 1 : -1
    a.play()
  }
  for (const [,line] of part.words) {
    if (out) eraseLine(line)
    else {
      line.from = null
      line.start = performance.now()-line.progress*line.duration*1000
      printing = true
    }
  }
}

function finishTransition() {
  if (!erasing) return
  const {scene,layers,resize} = erasing
  for (const {clock} of layers.values()) if (clock.playState !== 'finished') return
  erasing = null
  const returning = nodeId === visibleNode
  const local = !!(visibleNode && nodeId)
  scene.removeAttribute('aria-busy')
  for (const {out,clock,animations,paused,words} of layers.values()) {
    clock.cancel()
    for (const a of animations) if (returning || local || a.effect.target === canvas) a.cancel()
    if (!out) for (const a of paused) a.play()
    else for (const [el] of words) lettering.delete(el)
  }
  if (returning) {
    if (chosen) {
      pinned = chosen
      chosen = null
    }
    refreshReadings(false)
    if (!nodeId) drawRouteHistory()
    updateShell()
    loadDials()
  } else {
    if (!local) {
      // Leave the last unfinished rim behind the fresh sheet for one short beat.
      ctx.clearRect(0,0,canvas.width,canvas.height)
      scene.id = 'retiring'
      scene.style.pointerEvents = 'none'
      for (const el of scene.querySelectorAll('[id]:not(mask,clipPath)')) el.removeAttribute('id')
      scene.insertAdjacentHTML('beforebegin','<g id="scene"></g>')
      scene.animate({opacity:0},{duration:190,fill:'forwards'}).onfinish = ()=>scene.remove()
    }
    mountScene(true,local)
  }
  if (resize) layout(false,true)
}

function changeScene(id) {
  if (nodeId === id || !routes.length) return
  if (callouts.size) showCallout(null)
  if (dialNote) showReading(null)
  hover = null
  if (!visibleNode && id && !erasing) savedRoute = routes[pinned?.route]?.key
  nodeId = id
  if (id) chosen = null
  else if (visibleNode && !chosen && savedRoute) {
    const route = routes.findIndex(r=>r.key===savedRoute)
    if (route >= 0) chosen = {route,name:routeName(route),tile:0}
  }
  loadDials()
  if (reduced.matches && !erasing) return mountScene(true,!!(visibleNode && id))
  if (!erasing) {
    sheet.querySelector('#retiring')?.remove()
    const scene = sheet.querySelector('#scene')
    scene.setAttribute('aria-busy','true')
    erasing = {scene,layers:new Map()}
  }
  if (visibleNode) {
    directLayer('content',id !== visibleNode)
    if (hostNode(nodeById.get(visibleNode))) directLayer('resources',!id || !hostNode(nodeById.get(id)))
  }
  directLayer('frame',!!visibleNode !== !!id)
}

function navigate(id) {
  if (id === nodeId) return
  history.pushState(null,'',id ? '#/node/'+id : location.pathname+location.search)
  changeScene(id)
}

// Match the surviving strokes in drawing order, independently for each dial.
// A phone can gain or lose viewport height several times during a single stroke.
function drawingClocks() {
  const counts = new Map(), clocks = new Map()
  for (const animation of sheet.getAnimations({subtree:true})) {
    const {animationName:name,effect} = animation
    if (!name || effect.target.closest('#retiring')) continue
    const el = effect.target
    const scope = el.closest('[id]').id.replace(/^(daySweep|minuteSweep)\d+$/,'$1')
    const key = scope+'/'+name
    const i = counts.get(key) || 0
    counts.set(key,i+1)
    clocks.set(key+'/'+i,animation)
  }
  return clocks
}

function keepDrawing() {
  const clocks = new Map()
  for (const [key,a] of drawingClocks()) {
    const {delay,duration} = a.effect.getTiming()
    clocks.set(key,{delay,duration,time:a.currentTime || 0})
  }
  const textKey = el => el.getAttribute('href') || el.style.textAnchor
  const words = new Map([...lettering].filter(([el,line])=>el.isConnected && !line.outgoing)
    .map(([el,line])=>[textKey(el),line]))
  const start = paperStart, since = signature?.since
  return () => {
    paperStart = start
    const elapsed = performance.now()-start
    for (const [key,a] of drawingClocks()) {
      const before = clocks.get(key)
      if (before) a.effect.updateTiming({delay:before.delay,duration:before.duration})
      a.currentTime = before?.time ?? elapsed
    }
    lightSpirals(elapsed/1000)
    for (const [el,line] of lettering) {
      const before = words.get(textKey(el))
      if (before) Object.assign(line,{start:before.start,at:before.at,duration:before.duration})
      else line.start -= elapsed
    }
    drawLetters(performance.now())
    if (signature) {
      signature.since = since || 0
      moveSignature(0)
    }
  }
}

function layout(firstSnapshot = false, resize = false) {
  if (!snapshot) return drawPaper(!!requestedNode())
  const restore = resize && !reduced.matches && sheet.querySelector('#scene') && keepDrawing()
  const switchingRoute = !!turn
  const age = phaseTime-departure, rest = pen?.rest, time = phaseTime
  if (erasing) {
    for (const {clock,animations} of erasing.layers.values()) {
      clock.cancel()
      for (const a of animations) a.cancel()
    }
    erasing = null
  }
  const { width, height } = sheet.getBoundingClientRect()
  if (!routes.length) {
    cancelAnimationFrame(frame)
    cancelAnimationFrame(backgroundFrame)
    lettering.clear()
    pinned = hover = chosen = dialNote = null
    callouts.clear()
    sheet.replaceChildren()
    for (const layer of [ctx,labels]) layer.canvas.width = 0
    document.title = 'EPICYCLE'
    return
  }
  if (resize && !nodeId && !chosen && pinned?.route != null && routes[pinned.route] && (switchingRoute || routes[pinned.route].key === plotted.key)) {
    chosen = {route:pinned.route,name:routeName(pinned.route),tile:0}
  }
  if (!firstSnapshot || !sheet.querySelector(nodeId ? '#detail' : '#overview')) drawPaper(!!nodeId)
  mountScene()
  if (restore) {
    restore()
    if (!nodeId) {
      const position = switchingRoute ? 0 : rest >= 0 ? -outbound(plotted,0).rest+(Number.isFinite(rest) ? rest : 0) : age
      phaseTime = time
      departure = phaseTime-position
      pen = outbound(plotted,position)
      if (pen.rest >= 0 && plotted.rtt != null) pose(midPhase + 1.6*(1-Math.cos(pen.rest*.3)))
      reveal()
    }
  }
  const scale = devicePixelRatio
  for (const layer of [ctx,labels]) {
    layer.canvas.width = Math.round(width*scale)
    layer.canvas.height = Math.round(height*scale)
    layer.canvas.style.width = width+'px'
    layer.canvas.style.height = height+'px'
    layer.scale(scale,scale)
  }
  ink()
  startPen()
}

sheet.addEventListener('pointermove', event => {
  if (!routes.length || erasing || event.pointerType !== 'mouse') return
  const item = inspect(event.target, event)
  if (item?.name === hover?.name && item?.tile === hover?.tile &&
      item?.hop === hover?.hop && item?.anchor === hover?.anchor) return
  hover = item?.inside ? null : item
  highlight()
})
sheet.addEventListener('pointerleave', () => {
  hover = null
  highlight()
})
// Touch adjustment can snap a tap to a neighbouring circle before click.
let tap
sheet.addEventListener('pointerdown', event => {
  if (routes.length && !erasing && event.pointerType === 'touch') {
    tap = inspect(document.elementFromPoint(event.clientX, event.clientY), event)
  }
})
sheet.addEventListener('click', event => {
  if (!routes.length) return
  if (erasing) {
    tap = undefined
    const id = event.target.closest('[data-switch]')?.dataset.switch
    if (id) navigate(id === nodeId ? '' : id)
    else if (nodeId && !insideDial(event)) navigate('')
    return
  }
  choose(event.pointerType === 'touch' && tap !== undefined ? tap : inspect(event.target,event))
  tap = undefined
})
window.addEventListener('popstate', () => changeScene(addressNode()))
window.addEventListener('resize', () => {
  if (!sheet.firstChild) return
  if (erasing) erasing.resize = true
  else layout(false,true)
})
reduced.addEventListener('change', () => layout())
