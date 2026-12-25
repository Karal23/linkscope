'use strict'

// A node owns one mark on the rim, regardless of how many routes use it.
const nodeTitle = id => nodeById.get(id).name
const adjacentLinks = id => links.filter(link => link.from === id || link.to === id)
const otherEnd = (link,id) => link.from === id ? link.to : link.from
const percentage = value => value == null ? '—' : Math.round(value)+'%'

function nodeCorners(node,limit) {
  const {os, kernel, arch, virt, processor, cores} = node.host || {}
  const pair = (a,b) => [a,b].filter(Boolean).join(' · ')
  // Keep the kernel and CPU model visible on phones before shortening the arc.
  let system = pair(os,kernel)
  let cpu = processor && (cores ? cores+' × ' : '')+processor
  if (system.length > limit) system = system.replace(/ \([^)]+\)/,'').replace(' GNU/Linux','')
  if (system.length > limit) system = system.replace(' · ','·')
  if (cpu?.length > limit) cpu = cpu.replaceAll('(R)','').replace(' Processor','')
  return [
    system || node.place,
    pair(arch,virt) || node.provider,
    cpu || node.role,
    'z(t) = Σ aₖ · e^{i(nₖ t + φₖ)}'
  ]
}

function nodeUptime(node) {
  const boot = node.reading?.boot
  return boot && boot <= liveNow ? (liveNow-boot)/86400000 : null
}

function shortUptime(days) {
  return days < 1/24 ? Math.floor(days*1440)+'m' :
    days < 1 ? Math.floor(days*24)+'h' : Math.floor(days)+'d'
}

function nodeState(node) {
  if (node.state === 'online') {
    const days = nodeUptime(node)
    return days == null ? 'Online' : 'Up '+shortUptime(days)
  }
  return node.state[0].toUpperCase()+node.state.slice(1)
}

function byteSize(value) {
  if (value == null) return '—'
  const units = ['B','KB','MB','GB','TB','PB']
  let unit = 0
  while (value >= 1000 && unit < units.length-1) {
    value /= 1024
    unit++
  }
  const places = !unit || value >= 100 ? 0 : value >= 10 ? 1 : 2
  return value.toFixed(places)+' '+units[unit]
}

const byteRate = mbps => mbps == null ? '—' : byteSize(mbps*125000)+'/s'

function nodeReadings(id) {
  const node = nodeById.get(id)
  if (node.state !== 'online') {
    const count = adjacentLinks(id).length
    return nodeState(node)+' · '+count+' link'+(count === 1 ? '' : 's')
  }
  const {cpu,ram,down,up} = node.reading
  return `cpu ${percentage(cpu)}  mem ${percentage(ram)}  ↓ ${byteRate(down)}   ↑ ${byteRate(up)}`
}

// Keep the same hit areas as readings and historical series arrive.
const reading = body => `<g ${button('','data-reading')}>${body}</g>`
function setReading(control,label,above = '',below = '') {
  control.setAttribute('aria-label',label)
  control.dataset.above = above
  control.dataset.below = below
}

function switchPoint(id,p,active,at,hit) {
  const label = active ? 'Back to routes' : nodeTitle(id)
  const marker = (active ? circle(6,1,1,traceAt(at,.38,'selected-node'),p) : '') +
    appear(circle(active ? 2.5 : 1.85,active ? 1 : .77,.9,'class="solid node-point"',p),at)
  return `<g ${button(label,`data-switch="${escapeHtml(id)}"`)}>${marker}${circle(hit,1,0,'class="hit"',p)}</g>`
}

// Interpolate the quantities that the instruments encode, including the area
// of a flow circle. A second reading picks up at the current visible value.
const instrumentTweens = new Map()
function dialValue(el,value,paint) {
  const previous = instrumentTweens.get(el)
  if (previous?.to === value) return
  const from = previous?.value ?? value
  if (reduced.matches || from === value) {
    paint(value)
    instrumentTweens.set(el,{value,to:value})
  } else {
    instrumentTweens.set(el,{value:from,from,to:value,at:performance.now(),paint})
  }
}

function advanceInstruments() {
  const t = performance.now()
  for (const tween of instrumentTweens.values()) {
    if (!tween.paint) continue
    const p = clamp((t-tween.at)/900,0,1)
    tween.value = mix(tween.from,tween.to,penEase(p))
    tween.paint(tween.value)
    if (p === 1) tween.paint = null
  }
}

const resourceNames = ['CPU','RAM','Disk','Traffic']

const bandSize = s => clamp(s*.0115,8,10)
const titleSize = s => clamp(s*.018,11,16)
const hostNode = node => node.kind === 'agent'

function nodeBands(s,node,edges,swap) {
  const r = s*.424, fs = bandSize(s)
  const host = hostNode(node)
  const count = host ? 4 : edges.length
  const name = host ? 'resource' : 'peerBand'
  return '<g class="node-bands '+(host ? 'host-bands' : 'link-bands')+'">'+repeat(count,i=>{
    const radius = r*(host ? .846-i*.086 : count === 1 ? .69 : .81-i*.24/(count-1))
    const at = (swap ? .06 : .5)+i*Math.min(.15,.5/count)
    const ink = path('',.18,.7,'class="track"') + path('',.92,1,'class="level"') +
      (host ? '' : path('',.88,.85,'class="baseline"'))
    return reading(sweep('band'+i,r,ink,at,swap ? .85 : 1.16) +
      typeset(curved(name+i,'',radius,-90,fs,fs*.06,host ? .7 : .78),(swap ? 2 : 1.3)+i*.22) +
      circle(radius,1,r*(host ? .085 : .32/count),'stroke="transparent"'))
  })+'</g>'
}

function resourceScale(s,control,letters) {
  const r = s*.424, radius = control.lastElementChild.r.baseVal.value
  // Reserve a fixed opening so crossing 9% to 10% never rotates the scale.
  const gap = Math.max(12,(letters*.67+1.5)*bandSize(s)/(2*radius*rad))
  const mark = (k,f=1) => {
    const a = -90+gap+(360-2*gap)*k/99
    return line(point(radius-r*.022,a),point(radius-r*.022+r*.044*f,a))
  }
  const ticks = Array.from({length:100},(_,k)=>mark(k))
  control.querySelector('.track').setAttribute('d',ticks.join(''))
  const level = control.querySelector('.level')
  const base = control.querySelector('.baseline')
  if (base) control.markBase = fraction => {
    const a = -90+gap+(360-2*gap)*fraction
    base.setAttribute('d',fraction == null ? '' : line(point(radius+r*.026,a),point(radius+r*.047,a)))
  }
  return value => {
    const n = Math.floor(value)
    level.setAttribute('d',ticks.slice(0,n).join('')+(value > n ? mark(n,value-n) : ''))
  }
}

function coreDial(s,id) {
  const r = s*.424
  const size = titleSize(s)
  const title = curved('identity',nodeTitle(id),s*.468,-90,size,size*.32,.95)
  const status = curved('uptime','',s*.466,90,clamp(s*.014,10,13),1.15,.76)
  let body = typeset(title,2,.09) +
    `<g id="current">${typeset(status,2.2,.025)}</g>`
  body += nodeBands(s,nodeById.get(id),adjacentLinks(id),false)
  body += '<g class="seal"></g>' + appear(dot([0,0],1.25,.86),.1)
  body += nodes.map((node,i) => {
    const angle = 360*(i+.375)/nodes.length-90
    return switchPoint(node.id,point(r*.933,angle),node.id===id,.44+i*Math.min(.024,.75/nodes.length),
      Math.min(16,r*.09,r*2.8/nodes.length))
  }).join('')
  return body
}

function updateCore(panel,s,node,edges) {
  const count = edges.length
  const total = count+' link'+(count === 1 ? '' : 's')
  const state = nodeState(node)
  const status = s < 450 ? (hostNode(node) ? state : total) : state+' · '+total
  setLabel(panel.querySelector('#current textPath'),status)
  // Every neighbour uses the same time scale. The slender outer mark is its baseline.
  if (!hostNode(node)) {
    const scale = 50*Math.ceil(Math.max(1,...edges.flatMap(l=>[l.baseline || 0,l.reading.latency || 0]))/50)
    panel.querySelectorAll('[data-reading]').forEach((control,i) => {
      const edge = edges[i], name = nodeTitle(otherEnd(edge,node.id))
      const ms = edge.reading.latency, base = edge.baseline
      const peer = name.length > 15 ? name.slice(0,14)+'…' : name
      setLabel(control.querySelector('textPath'),peer+' '+(ms == null ? '—' : Math.round(ms)+'ms'))
      const prefix = s < 450 && base != null ? '' : name+' · '
      setReading(control,prefix+latency(ms)+(base == null ? '' : ' · base '+latency(base)))
      control.paintScale ??= resourceScale(s,control,peer.length+7)
      control.markBase(base == null ? null : base/scale)
      dialValue(control,100*(ms ?? 0)/scale,control.paintScale)
    })
    return
  }
  const {cpu,ram,disk} = node.reading || {}
  const quota = node.quotaGiB > 0 && node.usedGiB != null ? 100*node.usedGiB/node.quotaGiB : null
  const bands = [cpu,ram,disk,quota]
  panel.querySelectorAll('[data-reading]').forEach((control,i) => {
    const value = bands[i]
    const label = resourceNames[i]+' '+(i === 3 && node.unlimited ? '∞' : percentage(value))
    if (control.getAttribute('aria-label') !== label) {
      setReading(control,label)
      setLabel(control.querySelector('textPath'),label)
    }
    control.paintScale ??= resourceScale(s,control,resourceNames[i].length+5)
    dialValue(control,clamp(value ?? 0,0,100),control.paintScale)
  })
}

// Midnight is at twelve. Empty bins and the day boundary lift the pen.
function clockTrace(points,position,width) {
  const midnight = liveNow - now*60000 - liveNow%60000
  const yesterday = [], today = []
  for (const p of points) {
    const run = p.t < midnight ? yesterday : today
    run.push(position(p,localMinute(p.t)/4-90))
  }
  return path(seriesPath(yesterday),.25,width)+path(seriesPath(today),.8,width)
}

const detailScale = () => clamp(tiles[0].s*.43/340,.7,1.12)

// A history response may arrive after its empty mask already opened. Start
// that stroke when it has ink, without replaying it on ordinary heartbeats.
function drawHistory(group,points,drawSeries) {
  const day = calendarDay()
  if (group.points === points && group.day === day) return
  group.points = points
  group.day = day
  const fresh = !group.hasChildNodes()
  group.innerHTML = points?.length ? drawSeries(points) : ''
  if (fresh && group.hasChildNodes() && !reduced.matches) {
    const mask = group.parentNode.previousElementSibling
    const sweep = mask.firstElementChild.getAnimations()[0]
    const delay = sweep.effect.getTiming().delay
    if (sweep.currentTime > delay) {
      sweep.currentTime = delay
      sweep.play()
    }
  }
}

function networkHistory(r,swap,node,edges) {
  const count = hostNode(node) ? 1 : edges.length
  return repeat(count,i=>sweep('netSweep'+i,r,'<g class="hours"></g>',
    (swap ? .18 : 1.3)+i*.09,swap ? .94 : 1.6,now/4-90))
}

function flowCircles(r,node,swap) {
  if (!hostNode(node)) return ''
  const at = swap ? .28 : 1.6
  return group(-r*.15,0,compass(r*.42,at,.8,.8),'class="flow"') +
    group(r*.15,0,compass(r*.42,at+.3,.8,.55,'netOut'),'class="flow"')
}

function networkDial(s,id,edges) {
  const r = s*.4, size = detailScale()
  const node = nodeById.get(id)
  const gap = r < 112 ? r*.055 : r*.11
  const hours = ['00','06','12','18'].map((h,i) => typeset(
    curved('netHour'+i,h,r*1.075,i*90-90,8.5*size,.85*size,.38),3.1+i*.08,0)).join('')
  const rate = (x,anchor,alpha,at) => typeset(
    `<text class="speed" x="${x}" y="${r*.49}" style="text-anchor:${anchor}" font-size="${9.5*size}" opacity="${alpha}"></text>`,at,.04)
  return compass(r,.35,1,.82) + ringAt(r*.78,.8,.8,.18,.6) +
    sweep('netHours',r,path(ticks(r*.915,r*.95,24,6,r*.04),.5,.7),1,.6) + hours +
    '<g class="net-history">'+networkHistory(r,false,node,edges)+'</g>' +
    '<g class="net-hand">'+path(line([r*.64,0],[r*1.04,0]),.7,.8,traceAt(2.8,.35)) +
      appear(dot([r*1.04,0],1.5,.75),3.1)+'</g>' +
    appear(dot([0,0],1.3,.8),.3) +
    '<g class="flow-pair">'+flowCircles(r,node,false)+'</g>' +
    rate(-gap,'end',.8,2.4) + rate(gap,'start',.6,2.6) +
    typeset(curved('rates','',r*1.17,90,9.5*size,.57*size,.6),3.1,.025) +
    reading(circle(r,1,0,'class="hit"'))
}

// Downstream bends out, upstream in. Give each its own range so both remain legible.
function trafficTrace(points,r,key,sign) {
  const rates = points.map(p=>p.v?.[key]).filter(v=>v!=null)
  if (!rates.length) return ''
  const low = Math.min(...rates)*.8
  const span = Math.max(1/125000,Math.max(...rates)-low)
  let ticks = ''
  const trace = clockTrace(points,({v,t},a)=>{
    if (v?.[key] == null) return null
    const radius = r*(.78+sign*.17*(.06+.94*(v[key]-low)/span))
    const p = point(radius,a)
    if (localMinute(t)%60 < 5) ticks += line(point(r*.78,a),p)
    return p
  },.95)
  return trace+path(ticks,.3,.5)
}

function updateNetwork(panel,s,node,edges,histories) {
  const r = s*.4
  const total = key => edges.length && edges.every(l=>l.reading[key] != null) ?
    sum(edges.map(l=>l.reading[key])) : null
  const down = node.sourceIp ? total('reverse') : node.reading?.down
  const up = node.sourceIp ? total('forward') : node.reading?.up
  const speeds = [down,up].map((v,i)=>{
    if (v == null) return ''
    const rate = byteRate(v)
    return (i ? '↑ ' : '↓ ')+(r < 112 ? rate.replace(' ','') : rate)
  })
  const host = hostNode(node)
  panel.querySelectorAll('.speed').forEach((el,i)=>setLabel(el,host ? speeds[i] : ''))
  const period = !node.resetDay ? 'total' : node.resetDay === 1 ? 'month' : 'cycle'
  const usage = node.billingDownBytes != null ?
    period+'  ↓ '+byteSize(node.billingDownBytes)+'   ↑ '+byteSize(node.billingUpBytes) : ''
  const label = speeds.filter(Boolean).join(' · ')
  setLabel(panel.querySelector('#rates + text textPath'),host ? usage : label || 'P50 · P95')
  panel.querySelector('.net-hand').setAttribute('transform',`rotate(${(now+liveNow%60000/60000)/4-90})`)
  const control = panel.querySelector('[data-reading]')
  if (!host) {
    control.dataset.linkDial = 'range'
    setReading(control,'24h · P50 · P95')
    panel.querySelectorAll('.hours').forEach((el,j)=>{
      const history = histories[j]
      const {radius,gap} = latencyBand(edges.length,j)
      drawHistory(el,history?.points,rows => ribbon(rows.map(row=>{
        if (row.p50 == null) return null
        const base = history.stats.p50 ?? row.p50
        const a = localMinute(row.t)/4-90
        const at = ms => point(r*(radius+.45*gap*Math.tanh(3*(ms-base)/Math.max(1,base))),a)
        return {low:at(row.p50),high:at(row.p95)}
      })))
    })
    return
  }
  delete control.dataset.linkDial
  setReading(control,'Network · '+(label || 'No data'),...speeds)
  const points = getHostDial(node.id)?.points
  drawHistory(panel.querySelector('.hours'),points,rows =>
    trafficTrace(rows,r,'down',1)+trafficTrace(rows,r,'up',-1))
  // Both live circles use the same area scale, independent of the two history curves.
  const peak = Math.max(1/125000,down || 0,up || 0,...(points || []).flatMap(({v})=>[v?.down || 0,v?.up || 0]))
  panel.querySelectorAll('.flow').forEach((flow,i) => {
    const value = i ? up : down
    flow.style.visibility = value == null ? 'hidden' : ''
    dialValue(flow,value == null ? 0 : value/peak,area=>{
      const radius = Math.max(1,r*.42*Math.sqrt(area))
      flow.querySelector('circle:not(mask circle)').setAttribute('r',radius)
      const hand = flow.querySelector('.compass')
      if (hand) {
        hand.querySelector('path').setAttribute('d',line([0,0],[radius,0]))
        hand.querySelector('circle').setAttribute('cx',radius)
      }
    })
  })
}

// Each neighbour has a separate reference radius and a bounded deviation.
function latencyBand(count,i) {
  const gap = count < 4 ? [0,.32,.24,.2][count] : .64/count
  const outer = count < 4 ? [0,.6,.72,.78][count] : .8
  return {radius:outer-i*gap,gap}
}

function latencyHistory(r,edges,swap) {
  return edges.map((link,j) => {
    const {radius,gap} = latencyBand(edges.length,j)
    const at = Math.min(.25,1/edges.length)*j
    return reading(ringAt(r*radius,(swap ? 0 : 1)+at*.4,.5,.1,.5) +
      sweep('linkSweep'+j,r,'<g class="latency-day"></g>',(swap ? .22 : 1.3)+at,swap ? .86 : 1.21,now/4-90) +
      circle(r*radius,1,r*gap,'stroke="transparent"'))
  }).join('')
}

function latencyDial(s,id,edges) {
  const r = s*.4, size = 9*detailScale()
  return compass(r,.55,.9,.82) +
    sweep('latencySweep',r,path(ticks(r*.94,r*.98,24),.35,.6),1,.5) +
    appear(dot([0,0],1.1,.8),.5) + '<g class="neighbours">'+latencyHistory(r,edges,false)+'</g>' +
    typeset(curved('pingTop','',r*1.13,-90,size,size*.06,.7),2.3,.03) +
    typeset(curved('ping','',r*1.13,90,size,size*.06,.7),2.4,.03)
}

function latencyTrace(points,r,band) {
  const seen = points.map(p=>p.p50).filter(ms=>ms!=null).sort((a,b)=>a-b)
  const quantile = q => seen[Math.floor(seen.length*q)] ?? 0
  const median = quantile(.5)
  const spread = Math.max(1,quantile(.9)-quantile(.1))
  const deviation = Math.min(.07,band.gap*.43)
  let misses = ''
  const trace = clockTrace(points,(p,a)=>{
    if (p.p50 == null) {
      if (p.fails) misses += dot(point(r*band.radius,a),.9,.5)
      return null
    }
    const change = clamp((p.p50-median)/(spread*1.2),-1,1)
    return point(r*(band.radius+deviation*change),a)
  },.8)
  return trace+misses
}

function latencyLabels(panel,r,peers,values) {
  const size = 9*detailScale()
  const limit = Math.floor(136*rad*r*1.13/(size*.66))
  let parts = peers.map((n,i)=>n.name+' '+values[i])
  if (parts.join('   ').length > limit) {
    parts = peers.map((n,i)=>(n.kind === 'reference' ? n.provider : n.name)+' '+values[i])
  }
  // Keep the outer-to-inner order on narrow dials by using the upper arc as well.
  const split = parts.length > 1 && parts.join('  ').length > limit ? Math.ceil(parts.length/2) : 0
  function row(items,start) {
    let text = items.join('   ')
    if (text.length > limit) text = items.join('  ')
    if (text.length > limit) {
      const room = Math.floor((limit-2*(items.length-1))/items.length)
      text = items.map((s,k)=>{
        if (s.length <= room) return s
        const ms = values[start+k]
        return s.slice(0,Math.max(1,room-ms.length-2))+'… '+ms
      }).join('  ')
    }
    return fitLabel(text,r*1.13,size,size*.06)
  }
  setLabel(panel.querySelector('#pingTop + text textPath'),row(parts.slice(0,split),0))
  setLabel(panel.querySelector('#ping + text textPath'),row(parts.slice(split),split) || 'No links')
}

function lossRate(value) {
  return value == null ? '—' : value > 0 && value < .05 ? '<0.1%' : Number(value.toFixed(1))+'%'
}

function updateLatency(panel,s,id,edges,histories) {
  const r = s*.4
  const peers = edges.map(edge=>nodeById.get(otherEnd(edge,id)))
  const averages = histories.map(h=>h?.stats.avg == null ? '—' : Math.round(h.stats.avg)+'ms')
  const host = hostNode(nodeById.get(id))
  latencyLabels(panel,r,peers,host ? averages : histories.map(h=>lossRate(h?.stats.loss)))
  panel.querySelectorAll('[data-reading]').forEach((control,j) => {
    const edge = edges[j], history = histories[j], name = peers[j].name
    const loss = history?.stats.loss
    if (!host) {
      const {radius,gap} = latencyBand(edges.length,j)
      control.dataset.linkDial = 'loss'
      setReading(control,name+' · 24h '+lossRate(loss))
      drawHistory(control.querySelector('.latency-day'),history?.points,rows=>
        clockTrace(rows,(p,a)=>p.loss == null ? null :
          point(r*(radius-gap*.43*Math.sqrt(p.loss/100)),a),.8))
      return
    }
    const baseline = edge.baseline ?? history?.baseline
    const ms = edge.reading.latency
    const delay = baseline == null ? latency(ms) : baseline.toFixed(1)+' → '+latency(ms)
    const rate = loss == null ? '' : ' · '+(edge.mode === 'TCP' ? 'timeout ' : 'loss ')+lossRate(loss)
    const day = name+' · 24h '+averages[j]
    setReading(control,day+rate+' · '+delay,day,delay+rate)
    drawHistory(control.querySelector('.latency-day'),history?.points,
      rows => latencyTrace(rows,r,latencyBand(edges.length,j)))
  })
}

function seedBed(r) {
  return '<clipPath id="seedClip">'+circle(r+1)+'</clipPath>' +
    '<g class="solid seeds" clip-path="url(#seedClip)" opacity=".75"></g>'
}

// Retract in reverse planting order with one reversible radial clip.
function retractSeeds(seeds,delay=0,duration=260) {
  const clip = seeds.previousElementSibling.firstElementChild
  const extent = clip.r.baseVal.value*.9*Math.sqrt(seeds.childElementCount / +seeds.dataset.capacity)+1
  return clip.animate({r:[extent+'px','0px']},{delay,duration,easing:'ease-in',fill:'forwards'})
}

function processDial(s) {
  const r = s*.4, size = 9*detailScale()
  return appear(dot([0,0],1,.8),.7) + compass(r,.75,.8,.82) +
    '<g class="seed-bed">'+seedBed(r)+'</g>' +
    typeset(curved('golden','θₙ = n · 137.5°',r+Math.max(r*.12,size),-90,size,size*.06,.3),2.4,.03) +
    typeset(curved('processCount','',r+Math.max(r*.13,size),90,size,size*.04,.6),2.6,.02) + reading(circle(r,1,0,'class="hit"'))
}

function updateProcesses(panel,s,node,swap,histories) {
  const {procs,tcp,udp} = node.reading || {}
  const r = s*.4
  let label = [procs,tcp,udp].every(v=>v == null) ? '—' :
    `procs ${procs ?? '—'}  tcp ${tcp ?? '—'}  udp ${udp ?? '—'}`
  let count = Math.min(2000,procs ?? 0)
  const hit = panel.querySelector('[data-reading]')
  if (!hostNode(node)) {
    // Match five-minute slots by index. Individual requests can end seconds apart.
    const series = histories.filter(Boolean).map(h=>h.points)
    count = series.length ? series[0].filter((_,i)=>series.some(rows=>rows[i].n)).length : 0
    label = series.length ? count+' / '+series[0].length : '—'
    const samples = sum(series.map(rows=>sum(rows.map(p=>p.n))))
    setReading(hit,'Samples','24h · 5 min',series.length ? samples+' samples' : 'No data')
  }
  hit.style.display = hostNode(node) ? 'none' : ''
  const text = panel.querySelector('#processCount + text')
  const size = Math.min(8.5*detailScale(),136*rad*(r+Math.max(r*.13,9*detailScale()))/(.65*label.length))
  text.setAttribute('font-size',size)
  text.setAttribute('letter-spacing',size*.04)
  setLabel(text.querySelector('textPath'),label)

  // Keep the inner seeds in place across heartbeats. Only the rim gains or loses dots.
  const seeds = panel.querySelector('.seeds')
  const capacity = hostNode(node) ? Math.max(320,Math.ceil(count/80)*80) : 288
  if (!count && !seeds.childElementCount) return
  const opening = !seeds.dataset.capacity
  const position = k => point(r*.9*Math.sqrt((k+.5)/capacity),k*180*(3-Math.sqrt(5)))
  while (seeds.childElementCount > count) {
    const seed = seeds.lastElementChild
    if (reduced.matches) seed.remove()
    else {
      seeds.after(seed)
      seed.setAttribute('class','solid')
      seed.animate({opacity:[.75,0]},150).onfinish = () => seed.remove()
    }
  }
  if (+seeds.dataset.capacity !== capacity) {
    Array.from(seeds.children).forEach((el,k) => {
      const [x,y] = position(k)
      el.setAttribute('cx',x)
      el.setAttribute('cy',y)
    })
    seeds.dataset.capacity = capacity
  }
  const start = seeds.childElementCount
  if (start === count) return
  const step = Math.min(.006,1.8/(count-start))*(swap ? .5 : 1)
  const delay = opening ? swap ? .25 : 1.2 : 0
  seeds.insertAdjacentHTML('beforeend',repeat(count-start,i =>
    circle(Math.max(.6,r*.011),1,0,`style="--start:${delay+i*step}s"`,position(start+i))))
}

const dayBearing = i => -90+(i+.5)*12
function dayMarks(r,node,swap) {
  const count = hostNode(node) ? 30 : 12
  const today = circle(Math.min(4.5,r*.13),.55,.7,traceAt(swap ? .75 : 2.7,.4),point(r*.8,dayBearing(29)))
  return sweep('dayTicks',r,path(ticks(r*.9,r,count),.42,.65),swap ? .08 : 1.3,.55) +
    repeat(count,() => '<g class="day"></g>') + (hostNode(node) ? '<g class="today">'+today+'</g>' : '')
}

function daysDial(s,id) {
  const r = s*.4
  return appear(dot([0,0],1.2,.8),.8) + compass(r,.85,.9,.82) +
    '<g transform="rotate(90)">'+circle(r*.9,.2,.6,traceAt(1.25,.6))+'</g>' +
    '<g class="dates">'+dayMarks(r,nodeById.get(id),false)+'</g>' +
    circle(r,1,0,'class="hit" data-dial="days"')
}

function updateDays(panel,s,node,swap,histories) {
  const r = s*.4, scale = Math.min(1,r/33)
  const hit = panel.querySelector('.hit')
  if (!hostNode(node)) {
    hit.dataset.reading = ''
    hit.dataset.linkDial = 'spread'
    // The last hour, in twelve five-minute bins. Use the widest P50–P95
    // interval across the node's links, with the newest bin just before 12.
    hit.spreads = Array.from({length:12},(_,i)=>{
      const rows = histories.map(h=>h?.points.at(i-12)).filter(Boolean)
      const spreads = rows.filter(p=>p.p50!=null).map(p=>p.p95-p.p50)
      return {t:rows[0]?.t,ms:spreads.length ? Math.max(...spreads) : null}
    })
    if (!histories.some(Boolean)) {
      for (const mark of panel.querySelectorAll('.day')) {
        mark.replaceChildren()
        delete mark.dataset.depth
      }
      return
    }
    panel.querySelectorAll('.day').forEach((mark,i)=>{
      const {ms} = hit.spreads[i]
      const depth = ms == null ? null : r*(.37+.43*Math.tanh(ms/12))
      if (mark.dataset.depth === String(depth)) return
      const at = mark.hasChildNodes() ? 0 : swap ? .17+i*.03 : 1.6+i*.06
      mark.dataset.depth = depth
      const angle = i*30-75
      const p = point(depth ?? r*.37,angle)
      mark.innerHTML = depth == null ? circle(1,.3,.6,traceAt(at,.2),p) :
        path(line(point(r*.23,angle),p),.5,.7,traceAt(at,.24))+appear(dot(p,1.35,.85),at+.18)
    })
    return
  }
  delete hit.dataset.reading
  delete hit.dataset.linkDial
  panel.querySelectorAll('.day').forEach((mark,i) => {
    const value = node.availability?.[i]
    const a = dayBearing(i), p = point(r*.8,a)
    const at = mark.hasChildNodes() ? 0 : swap ? .17+i*.015 : 1.6+i*.03
    // Only redraw a mark if its shape changes, including at midnight.
    const depth = value == null ? null : value >= .999 ? 0 :
      +(r*(.82-.4*Math.min(1,Math.sqrt((1-value)/.2)))).toFixed(1)
    if (mark.dataset.depth === String(depth)) return
    mark.dataset.depth = depth
    if (depth == null) mark.innerHTML = circle(1.2*scale,.3,.6,traceAt(at,.2),p)
    else if (!depth) mark.innerHTML = appear(dot(p,1.25*scale,.7),at)
    else {
      const end = point(depth,a)
      mark.innerHTML = path(line(point(r*.84,a),end),.85,.8,traceAt(at,.25)) +
        circle(2.2*scale,.85,.8,traceAt(at+.2,.25),end)
    }
  })
}

function dayReading(dx,dy) {
  const i = Math.floor(((Math.atan2(dy,dx)/rad+450)%360)/12)
  const r = tiles[4].s*.4, a = dayBearing(i)
  const value = nodeById.get(nodeId).availability?.[i]
  const date = new Date((calendarDay()-29+i)*86400000)
  const day = date.toLocaleDateString('en-US',{month:'short',day:'numeric',timeZone:'UTC'})
  const rate = value == null ? 'No data' : value >= .99995 ? '100%' : (100*value).toFixed(2)+'%'
  return {dial:'days',name:day+(r < 28 ? ' ' : '  ')+rate,mark:path(line(point(r*.3,a),point(r*1.02,a)),.5,.6)}
}

const billingArc = at => path('',.85,1.3,traceAt(at,.7,'elapsed'))

function billingDial(s) {
  const r = s*.4, size = Math.min(8.5*detailScale(),r*.26)
  return compass(r,.9,.6,.82) + appear(dot([0,0],1,.8),.9) + billingArc(1.3) +
    typeset(curved('term','',r*1.135,90,size,size*.08,.65),1.6) +
    reading(circle(r,1,0,'class="hit"'))
}

function updateBilling(panel,s,node) {
  const {expiresOn,billingMonths} = node
  const end = Date.parse(expiresOn)/86400000
  const days = end-calendarDay()
  let through = 0
  if (expiresOn && billingMonths) {
    // Subtract calendar months, clipping the date to the last day of the
    // target month (e.g. a March 31 renewal starts on February 28 or 29).
    const start = new Date(expiresOn)
    const date = start.getUTCDate()
    start.setUTCMonth(start.getUTCMonth()-billingMonths+1,0)
    start.setUTCDate(Math.min(date,start.getUTCDate()))
    through = clamp(1-days/(end-start.getTime()/86400000),0,1)
  }
  const r = s*.4
  let label = expiresOn ? dueLabel(days) : 'T —'
  let above = expiresOn || 'No expiry set'
  if (!hostNode(node) && !expiresOn) {
    const paths = routes.filter(route=>route.nodes.includes(node.id))
    const active = paths.filter(route=>route.rtt != null).length
    through = active/Math.max(paths.length,1)
    label = active+' / '+paths.length
    above = 'Live routes'
  }
  panel.querySelector('.elapsed').setAttribute('d',through ? arc(r*.68,-90,-90+359.99*through) : '')
  const text = panel.querySelector('#term + text')
  const size = Math.min(8.5*detailScale(),r*.26,136*rad*r*1.135/(.69*label.length))
  text.setAttribute('font-size',size)
  text.setAttribute('letter-spacing',size*.08)
  setLabel(text.querySelector('textPath'),label)
  setReading(panel.querySelector('[data-reading]'),above,above)
}

function linkDialReading(control,event) {
  const {linkDial} = control.dataset
  const {x,y,s} = tiles[linkDial === 'spread' ? 4 : linkDial === 'loss' ? 2 : 1], r = s*.4
  const {left,top} = sheet.getBoundingClientRect()
  const dx = event.clientX-left-x, dy = event.clientY-top-y
  const angle = (Math.atan2(dy,dx)/rad+450)%360
  if (linkDial === 'spread') {
    const i = Math.floor(angle/30)
    const {t,ms} = control.spreads[i]
    const above = t == null ? '1h' : time(localMinute(t))
    const below = ms == null ? 'No data' : 'max P95−P50  '+latency(ms)
    return {dial:'days',name:above+' · '+below,above,below,
      mark:path(line(point(.18*r,i*30-75),point(r,i*30-75)),.8,.7)}
  }
  const edges = adjacentLinks(nodeId)
  if (!edges.length) return {inside:true}
  const {radius,gap} = latencyBand(edges.length,0)
  const index = clamp(Math.round((radius-Math.hypot(dx,dy)/r)/gap),0,edges.length-1)
  const edge = edges[index]
  const history = getDial(edge)
  const rows = history?.points
  if (!rows?.length) return {inside:true}
  const distance = row => Math.abs(shortTurn(angle,localMinute(row.t)/4))
  const row = rows.reduce((a,b)=>distance(a)<=distance(b) ? a : b)
  const a = localMinute(row.t)/4-90, mid = radius-index*gap
  const above = nodeTitle(otherEnd(edge,nodeId))+' · '+time(localMinute(row.t))
  const below = linkDial === 'loss' ?
    (edge.mode === 'TCP' ? 'Timeout ' : 'Loss ')+lossRate(row.loss)+' · 24h '+lossRate(history.stats.loss) :
    rangeLabel(row)
  const mark = path(line(point((mid-gap*.5)*r,a),point((mid+gap*.5)*r,a)),.95,.9)
  return {dial:'network',name:above+' · '+below,above,below,mark}
}

function fillNode(id) {
  instrumentTweens.clear()
  const detail = sheet.querySelector('#detail')
  detail.firstElementChild.insertAdjacentHTML('beforeend',coreDial(tiles[0].s,id))
  const edges = adjacentLinks(id)
  const panels = [['network',networkDial], ['latency',latencyDial],
    ['processes',processDial], ['days',daysDial], ['billing',billingDial]]
  detail.insertAdjacentHTML('beforeend',panels.map(([key,drawPanel],index)=>{
    const i = index+1
    const {x,y,s} = tiles[i]
    return group(x,y,drawPanel(s,id,edges),`data-panel="${key}" data-tile="${i}"`)
  }).join(''))
}

function refreshNode(id) {
  const node = nodeById.get(id)
  const edges = adjacentLinks(id)
  const histories = edges.map(link=>getDial(link))
  const detail = sheet.querySelector('#detail')
  const [core,network,ping,processes,days,billing] = detail.querySelectorAll('[data-panel]')
  const swap = detail.dataset.node && detail.dataset.node !== id
  detail.dataset.node = id
  if (swap) {
    // Only the node-specific strokes were erased. Preserve the scales,
    // compasses and text paths so their motion can continue uninterrupted.
    const s = tiles[0].s, size = titleSize(s)
    setLabel(core.querySelector('#identity + text textPath'),fitLabel(node.name,s*.468,size,size*.32))
    if (!hostNode(node) || core.querySelector('.link-bands')) {
      instrumentTweens.clear()
      core.querySelector('.node-bands').outerHTML = nodeBands(s,node,edges,true)
      network.querySelector('.flow-pair').innerHTML = flowCircles(tiles[1].s*.4,node,true)
    }
    network.querySelector('.net-history').innerHTML = networkHistory(tiles[1].s*.4,true,node,edges)
    ping.querySelector('.neighbours').innerHTML = latencyHistory(tiles[2].s*.4,edges,true)
    processes.querySelector('.seed-bed').innerHTML = seedBed(tiles[3].s*.4)
    days.querySelector('.dates').innerHTML = dayMarks(tiles[4].s*.4,node,true)
    billing.querySelector('.elapsed').outerHTML = billingArc(.15)
  }
  updateCore(core,tiles[0].s,node,edges)
  updateNetwork(network,tiles[1].s,node,edges,histories)
  updateLatency(ping,tiles[2].s,id,edges,histories)
  updateProcesses(processes,tiles[3].s,node,swap,histories)
  updateDays(days,tiles[4].s,node,swap,histories)
  updateBilling(billing,tiles[5].s,node)
  for (const marker of core.querySelectorAll('[data-switch]')) {
    const key = marker.dataset.switch
    const state = nodeById.get(key).state
    const offline = state === 'offline' || state === 'waiting'
    const active = key === id
    const p = marker.querySelector('.node-point')
    p.setAttribute('class','node-point '+(offline ? 'hollow '+state : 'solid'))
    p.setAttribute('r',active ? 2.5 : offline ? 2.8 : 1.85)
    p.setAttribute('opacity',active || offline ? 1 : .77)
    if (swap) {
      marker.setAttribute('aria-label',active ? 'Back to routes' : nodeTitle(key))
      marker.querySelector('.selected-node')?.remove()
      if (active) marker.insertAdjacentHTML('afterbegin',
        circle(6,1,1,traceAt(.03,.38,'selected-node'),[p.cx.baseVal.value,p.cy.baseVal.value]))
    }
  }
  updateSignature(core.querySelector('.seal'),node,swap)
}

// The three circles turn at fixed relative speeds. The SVG dash, however,
// travels by arc length. Map the same pen phase to distance along the seal.
const acceleration = .35
const lap = 2*Math.PI
let signature

function updateSignature(seal,node,swap) {
  const still = !hostNode(node) ? !adjacentLinks(node.id).some(l=>l.reading.latency != null) : node.state !== 'online' ||
    !['cpu','ram','disk','up','down','procs','tcp','udp'].some(key=>node.reading?.[key]!=null)
  if (!swap && signature?.seal === seal && signature.still === still) return
  const terms = epicycleTerms(node.id,tiles[0].s*.424*.38)
  const lengths = []
  const d = epicycleCurve(terms,900,still || reduced.matches ? null : lengths)
  signature = {seal,still,terms,since:0}
  if (still || reduced.matches) {
    const mark = path(d,still ? .35 : .85,.95,'class="signature"'+(still ? ' stroke-dasharray="3 4"' : ''))
    seal.innerHTML = reduced.matches ? mark : appear(mark,swap ? .32 : 1.8)
    return
  }
  const guides = terms.map(([r]) => '<g>'+circle(r,.2,.5)+path('',.5,.7)+'</g>').join('')
  const glow = '<radialGradient id="penLight"><stop stop-color="currentColor" stop-opacity=".3"/>' +
    '<stop offset="1" stop-color="currentColor" stop-opacity="0"/></radialGradient>' +
    circle(7,1,0,'fill="url(#penLight)"')
  seal.innerHTML = path(d,.85,.95,traceAt(swap ? .32 : 1.8,swap ? 2.4 : 3,'signature')) +
    '<g class="nib"><g>'+guides+glow+'</g>'+glint()+'</g>'
  const stroke = seal.querySelector('.signature').getAnimations()[0]
  const frames = []
  for (let i=0; i<lengths.length; i+=3) {
    const q = i/(lengths.length-1)*(1-acceleration/2)
    const offset = q < acceleration/2 ? Math.sqrt(2*acceleration*q) : q+acceleration/2
    frames.push({offset,strokeDashoffset:String(1-lengths[i]/lengths.at(-1))})
  }
  stroke.effect.updateTiming({easing:'linear'})
  stroke.effect.setKeyframes(frames)
  const nib = seal.querySelector('.nib')
  const tip = nib.lastElementChild
  tip.style.opacity = 1
  Object.assign(signature,{stroke,nib,tip,arms:nib.firstElementChild})
}

function moveSignature(delta) {
  advanceInstruments()
  const {stroke,nib,tip,arms,terms} = signature
  if (!stroke) return
  const timing = stroke.effect.getComputedTiming()
  // WebKit can report a finished animation just shy of 1.
  const p = stroke.playState === 'finished' ? 1 : timing.progress
  const moving = isLive() && p
  nib.style.opacity = moving ? Math.min(1,p*20) : 0
  if (!moving) return

  const q = p < acceleration ? p*p/(2*acceleration) : p-acceleration/2
  let angle = lap*q/(1-acceleration/2)
  if (p === 1) {
    // Continue with the exact speed at closure, then coast into a slow orbit.
    signature.since += delta
    const initial = lap/((1-acceleration/2)*timing.duration/1000)
    const decay = Math.exp(-signature.since/1.6)
    angle += .16*signature.since + (initial-.16)*1.6*(1-decay)
    arms.setAttribute('opacity',.3+.7*decay)
    trail(tip,t=>epicyclePoint(terms,t),angle,.1*lap)
  }
  let x = 0, y = 0
  terms.forEach(([r,n],i)=>{
    const dx = r*Math.sin(n*angle), dy = -r*Math.cos(n*angle)
    const arm = arms.children[i]
    arm.setAttribute('transform',`translate(${x},${y})`)
    arm.lastElementChild.setAttribute('d',line([0,0],[dx,dy]))
    x += dx
    y += dy
  })
  const head = `translate(${x},${y})`
  arms.lastElementChild.setAttribute('transform',head)
  if (p < 1) tip.lastElementChild.setAttribute('transform',head)
}
