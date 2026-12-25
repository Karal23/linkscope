// Epicycle drawing adapted for live Linkscope paths. See epicycle-LICENSE.txt.
// Draw only geometry here. Network readings join these same dials as they arrive.
'use strict'

const sheet = document.querySelector('#sheet')
const reduced = matchMedia('(prefers-reduced-motion: reduce)')
let tiles

const phi = (1 + Math.sqrt(5)) / 2
const rad = Math.PI / 180
const point = (r, a) => [r * Math.cos(a * rad), r * Math.sin(a * rad)]
const clamp = (x, lo, hi) => Math.max(lo, Math.min(hi, x))
const line = (a, b) => `M${a}L${b}`
const arc = (r, a, b) => `M${point(r, a)}A${r},${r} 0 ${Math.abs(b-a) > 180 ? 1 : 0} ${b > a ? 1 : 0} ${point(r, b)}`
const path = (d, opacity = 1, width = 1, attrs = '') =>
  `<path d="${d}" opacity="${opacity}" stroke-width="${width}" ${attrs}/>`
const circle = (r, opacity = 1, width = 1, attrs = '', [x, y] = [0, 0]) =>
  `<circle cx="${x}" cy="${y}" r="${r}" opacity="${opacity}" stroke-width="${width}" ${attrs}/>`
const dot = (p, r = 1.4, opacity = 1) => circle(r, opacity, 0, 'class="solid"', p)
const group = (x, y, content, attrs = '') => `<g transform="translate(${x},${y})" ${attrs}>${content}</g>`
const draw = 'class="draw" pathLength="1"'
const traceAt = (start, seconds, name = '') =>
  `class="draw ${name}" pathLength="1" style="--start:${start}s;--time:${seconds}s"`
const repeat = (count, fn) => Array.from({ length: count }, (_, i) => fn(i)).join('')

function ticks(r1, r2, count, major = 0, extra = 0) {
  return repeat(count, i => {
    const a = 360 * i / count - 90
    return line(point(r1 - (major && i % major === 0 ? extra : 0), a), point(r2, a))
  })
}

function fitLabel(text, r, size, spacing) {
  const limit = 140*rad*r
  const letters = [...String(text)]
  const width = c => size*(c.codePointAt(0)>255 ? 1 : .61)+spacing
  let used = 0
  for (let i=0;i<letters.length;i++) {
    used += width(letters[i])
    if (used > limit) {
      letters.splice(Math.max(0,i-2),letters.length,'…')
      break
    }
  }
  return letters.join('')
}

function curved(id, text, r, mid, size, spacing, opacity = 1) {
  const span = Math.sin(mid * rad) > 0 ? -70 : 70
  text = escapeHtml(fitLabel(text,r,size,spacing))
  // SVG counts the space after the final letter when centering the label.
  return `<path id="${id}" d="${arc(r, mid - span, mid + span)}" stroke="none"/>
    <text dx="${spacing/2}" font-size="${size}" letter-spacing="${spacing}" opacity="${opacity}"><textPath href="#${id}" startOffset="50%">${text}</textPath></text>`
}

// The original pen lays out the whole line first, then strikes whole characters.
// Keep the invisible suffix in the SVG so centred labels never shift as we type.
const penEase = t => t < .5 ? 4*t**3 : 1-4*(1-t)**3
function splitLine(el) {
  el.innerHTML = [...el.textContent].map(c => '<tspan opacity="0">'+escapeHtml(c)+'</tspan>').join('')
  return {letters:[...el.children], count:0}
}

function showLetters(row,progress) {
  const count = Math.ceil(row.letters.length*penEase(progress))
  while (row.count < count) row.letters[row.count++].removeAttribute('opacity')
  while (row.count > count) row.letters[--row.count].setAttribute('opacity','0')
}

const lettering = new Map()
const typeset = (body,at,pace=.045) => `<g data-print="${at}" data-pace="${pace}">${body}</g>`
let printing = false

function printLine(el,at,duration) {
  if (reduced.matches) return
  lettering.set(el,{row:splitLine(el),at,start:performance.now()+at*1000,duration,progress:0})
  printing = true
}

function printLabels(root,switching=false,offset=0) {
  if (reduced.matches) return
  for (const group of root.querySelectorAll('[data-print]')) {
    const el = group.querySelector('textPath') || group.querySelector('text')
    if (lettering.has(el)) continue
    const {print,pace} = group.dataset
    // The short scale labels each get the same beat regardless of digit count.
    const duration = pace === '0' ? .2 : Math.max(.3,[...el.textContent].length*pace)
    const shift = +(group.closest('[data-shift]')?.dataset.shift || 0)
    printLine(el,(+print+shift)*(switching ? .45 : 1)+offset,duration*(switching ? .8 : 1))
  }
}

// Heartbeats and history can arrive while a line is still being printed.
function setLabel(el,value) {
  if (el.textContent === value) return
  el.textContent = value
  const line = lettering.get(el)
  if (line) {
    line.row = splitLine(el)
    showLetters(line.row,line.progress)
  }
}

function eraseLine(line,delay=0) {
  line.from = line.progress
  line.start = performance.now()+delay*1000
  line.duration = Math.min(line.duration,.35)
  printing = true
}

function drawLetters(timestamp) {
  printing = false
  for (const [el,line] of lettering) {
    if (!el.isConnected) {
      lettering.delete(el)
      continue
    }
    const elapsed = (timestamp-line.start)/(line.duration*1000)
    if (elapsed < 0) {
      printing = true
      continue
    }
    const leaving = line.from != null
    const progress = clamp(leaving ? line.from-elapsed : elapsed,0,1)
    if (line.progress !== progress) {
      line.progress = progress
      showLetters(line.row,progress)
    }
    if (leaving ? progress > 0 : progress < 1) printing = true
    else if (line.outgoing) {
      line.outgoing.remove()
      lettering.delete(el)
    }
  }
}

// Only redraw the short lit sections, leaving the full curves in place.
const glint = () => reduced.matches ? '' : '<g class="glint stream">' +
  repeat(6, i => path('',.75*((i+1)/6)**1.6,1)) +
  dot([0,0],1.3,.9) + '</g>'

function trail(el, at, head, length) {
  const step = length/36
  let p = at(head-length)
  for (let i=0; i<6; i++) {
    let d = 'M'+p
    for (let j=1; j<=6; j++) {
      p = at(head-length + (6*i+j)*step)
      d += 'L'+p
    }
    el.children[i].setAttribute('d', d)
  }
  el.lastElementChild.setAttribute('transform',`translate(${p})`)
}

let spirals, halos
function startBackground() {
  halos = Array.from(sheet.querySelectorAll('.halo'), (el,i) => ({
    el, r:tiles[i].s/Math.SQRT2, start:tiles[i].at+.7, tick:-1
  }))
  spirals = Array.from(sheet.querySelectorAll('.spiral'), curve => {
    const length = curve.getTotalLength()
    const at = d => {
      const p = curve.getPointAtLength(Math.max(0,d))
      return [p.x,p.y]
    }
    const lights = curve.parentNode.querySelectorAll('.stream')
    return {length, at, lights}
  })
}

function lightSpirals(t) {
  // Reveal each dotted circle as a growing arc, without a screen-sized mask.
  // After closing, move only its dashes and ease into a 1100s revolution.
  halos.forEach((halo,i) => {
    const {el,r,start} = halo
    const age = t-start
    if (age < 0) return
    if (halo.tick < 0) {
      el.setAttribute('d',arc(r,-90,-90+359.999*penEase(Math.min(1,age/1.6))))
      if (age < 1.6) return
    }
    const tick = Math.floor((age-1.6)*10)/10
    if (tick === halo.tick) return
    halo.tick = tick
    const elapsed = tick-3*(1-Math.exp(-tick/3))
    el.style.strokeDashoffset = ((i%2 ? 1 : -1)*elapsed*2*Math.PI*r/1100)%7
  })
  const size = 120*clamp(tiles[0].s*.43/340,.7,1.12)
  for (const {length,at,lights} of spirals) {
    lights.forEach((el,i) => {
      const age = t-3.25-i*6.5
      if (age < 0) return
      const u = (age%13)/13
      el.style.opacity = Math.sin(Math.PI*u)**.6
      trail(el,at,length*u,size)
    })
  }
}

function ruledLine(a,b,start,seconds=.3,opacity=.17,width=.65) {
  const nib = reduced.matches ? '' : circle(1.6,0,0,
    `class="solid rule-nib" style="--dx:${b[0]-a[0]}px;--dy:${b[1]-a[1]}px"`,a)
  return `<g style="--start:${start}s;--time:${seconds}s">` +
    path(line(a,b),opacity,width,draw) + nib + '</g>'
}

// A quarter turn per square. Mirror the lower spiral on long screens while
// keeping the readings themselves upright, with both large dials on the right.
function paper(w, h) {
  const pad = Math.round(Math.max(8, Math.min(w, h) * .022))
  const wide = w / h >= 1.12
  const phone = w / h < .56
  const ratio = wide ? phi : 1 / (phone ? Math.sqrt(5) : phi)
  const width = Math.min(w - 2 * pad, (h - 2 * pad) * ratio)
  const height = width / ratio
  const left = (w - width) / 2, top = (h - height) / 2
  tiles = []
  const edge = (a,b,at) => path(line(a,b),.08,.6,traceAt(at,.9))
  let ink = edge([0,top],[w,top],0) + edge([w,h-top],[0,h-top],.1) +
    edge([left,0],[left,h],.15) + edge([w-left,h],[w-left,0],.2) +
    ruledLine([left,top],[w-left,top],.05,.55,.22,.7) +
    ruledLine([w-left,h-top],[left,h-top],.15,.55,.22,.7)
  function cut(y, sh, start, mirror=false) {
    const first = tiles.length
    const mx = x => mirror ? w-x : x
    const arms = []
    ink += mirror ? `<g transform="translate(${w},0) scale(-1,1)">` : '<g>'
    let span = 0
    let x = left, sw = width, spiral = '', end
    for (let i = 0; i < 11; i++) {
      const s = Math.min(sw, sh)
      if (s < 3) break
      const side = (start + i) % 4
      const tx = side === 2 ? x + sw - s : x
      const ty = side === 3 ? y + sh - s : y
      tiles.push({ x: mx(tx + s / 2), y: ty + s / 2, s, at: span })
      span += s
      if (side === 0) x += s
      if (side === 1) y += s
      if (side % 2) sh -= s
      else sw -= s
      const ex = side === 0 ? x : tx, ey = side === 1 ? y : ty
      ink += ruledLine([ex,ey],side % 2 ? [ex+s,ey] : [ex,ey+s],.4+i*.12)
      end = [[tx+s, ty], [tx+s, ty+s], [tx, ty+s], [tx, ty]][side]
      arms.push([side === 0 || side === 3 ? tx+s : tx, side < 2 ? ty+s : ty, (side-2)*90])
      if (!i) spiral = 'M' + [tx, side === 1 ? ty : ty+s]
      spiral += `A${s},${s} 0 0 1 ${end}`
    }
    // Arc length is proportional to square size. Each phone spiral has its own clock.
    tiles.slice(first).forEach((tile,i) => {
      tile.at = .45+2.5*tile.at/span
      if (reduced.matches) return
      const [cx,cy,angle] = arms[i]
      ink += `<g transform="translate(${cx},${cy}) rotate(${angle})">` +
        `<g class="spiral-arm" opacity="0" style="--start:${tile.at}s;--time:${2.5*tile.s/span}s">` +
        path(line([0,0],[tile.s,0]),.3,.6) + dot([0,0],1.2,.5) + dot([tile.s,0],1.6,.95) + '</g></g>'
    })
    tiles.at(-1).end = [mx(end[0]),end[1]]
    ink += path(spiral,.3,.75,'class="spiral draw" pathLength="1"') + glint() + glint() + '</g>'
  }
  cut(top, phone ? width * phi : height, wide ? 0 : 1)
  if (phone) {
    const split = top + width * phi
    ink += edge([0,split],[w,split],.1) + ruledLine([left,split],[w-left,split],.15,.55,.22,.7)
    cut(split, width / phi, 0, true)
  }
  tiles.sort((a, b) => Math.round(b.s) - Math.round(a.s))
  tiles.slice(0,3).forEach(({ x, y, s }) => {
    const d = reduced.matches ? arc(s/Math.SQRT2,-90,269.999) : ''
    ink += group(x,y,path(d,.13,.6,'class="halo" stroke-dasharray="1 6"'))
  })
  return ink + '<g id="rings"></g>'
}

const appear = (body, start) => `<g class="appear" style="--start:${start}s">${body}</g>`
const ringAt = (r,start,seconds,opacity,width) =>
  `<g transform="rotate(-90)">${circle(r,opacity,width,traceAt(start,seconds))}</g>`

// A dashed path would start all the separate tick marks simultaneously.
// Sweep a sector instead, revealing the marks in dial order.
function sweep(id, r, body, start, seconds, from = -90) {
  if (reduced.matches) return body
  return `<mask id="${id}" maskUnits="userSpaceOnUse" x="-${r}" y="-${r}" width="${2*r}" height="${2*r}">
    <circle r="${r/2}" stroke="white" stroke-width="${r}" stroke-linecap="butt" transform="rotate(${from})" ${traceAt(start,seconds)}/>
    </mask><g mask="url(#${id})">${body}</g>`
}

function compass(r, start, seconds, opacity = .86, dashedId, width = 1) {
  const hand = path(line([0, 0], [r, 0]), .3, .6) + dot([r, 0], 1.6,.95) + dot([0,0],1.2,.5)
  // Reveal a dashed rim under the same rotating hand, one dash at a time.
  const rim = dashedId
    ? sweep(dashedId,r+1,circle(r,opacity,.8,'stroke-dasharray="3 3"'),start,seconds,0)
    : circle(r,opacity,width,draw)
  return `<g transform="rotate(-90)" style="--start:${start}s;--time:${seconds}s">` +
    rim + (reduced.matches ? '' : `<g class="compass">${hand}</g>`) + '</g>'
}

function instrument(s) {
  const r = s * .424
  const b = tiles[0].at
  const size = 13 * clamp(s*.43/340, .8, 1.12)
  const rim = '<g transform="rotate(180)">'+compass(r*1.035,b+.8,1,.28,null,.6)+'</g>' +
    sweep('rimSweep',r*1.05,
    `<g class="spin">${path(ticks(r * 1.006, r * 1.029, 180), .22, .55)}</g>` +
    `<g class="counter">${path(ticks(r * .958, r * .985, 120, 10, r * .018), .4, .65)}</g>`,b+1.3,1.1)
  return compass(r,b+.1,1.3,.9,null,1.1) + rim +
    '<g transform="rotate(180)">'+compass(r*.892,b+.9,1.1,.45,null,.7)+'</g>' +
    '<g id="ports"></g>' +
    typeset(curved('brand', 'EPICYCLE', s * .468, -90, size, size*.9, .92), 3.15, .09)
}

// Give the live marks and their captions the same shift as the empty frame.
function liveGroup(id,shift) {
  return `<g id="${id}" data-shift="${shift}" style="--lead:calc(var(--opening-lead,0s) + ${-shift}s)"></g>`
}

function historyDial(s) {
  const r = s*.4, b = tiles[1].at
  const hours = ['00', '06', '12', '18'].map((h, i) =>
    typeset(curved('hour'+i, h, r*1.081, i*90-90, clamp(r*.047, 8, 11), 1.1, .5),b+1.08+i*.08,0)).join('')
  return compass(r,b+.05,1,.82,null,.95) + liveGroup('dayGrid',b-.72) +
    sweep('hoursSweep',r*1.16,path(ticks(r*.94, r*.98, 24, 6, r*.054), .44, .66),b+.35,.85) + hours +
    appear(dot([0, 0], 1.2, .8),b) +
    liveGroup('contours',b-.72) + circle(r*1.14, 1, 0, 'class="hit" data-dial="history"')
}

// Leave enough circumference for sixty minute positions on compact screens.
const hourTrack = r => clamp(14/r,.6,.78)
function hourDial(s) {
  const r = s*.401, b = tiles[4].at
  return compass(r,b+.05,.9,.82) + ringAt(r*hourTrack(r),b+.27,.74,.22,.6) +
    appear(circle(1,.6,0,'class="solid pivot"'),b) +
    sweep('quarters',r,path(ticks(r*.87,r*.98,4),.5,.7),b+.24,.65) +
    liveGroup('hour',b-1.62) + circle(r,1,0,'class="hit" data-dial="hour"')
}

function renewalDial(s) {
  const r = s*.4, start = tiles[5].at
  return appear(dot([0,0],1,.8),start) + compass(r,start+.05,.7,.82,null,.9) +
    '<g id="renewals"></g>' + circle(r,1,0,'class="hit" data-dial="renew"')
}

function comparisonFrame(s) {
  const b = tiles[2].at
  return compass(s*.402,b+.05,.95,.82) + appear(dot([0,0],1.2,.8),b) + liveGroup('tracks',b-1)
}

function probeFrame(s) {
  const b = tiles[3].at
  return compass(s*.403,b+.05,.8,.82) + appear(dot([0,0],1.1,.8),b) + liveGroup('samples',b-1.35)
}

function overviewDrawing() {
  const tile = (i, fn, id) => group(tiles[i].x, tiles[i].y, fn ? fn(tiles[i].s) : '',
    `data-tile="${i}"` + (id ? ` id="${id}"` : ''))
  return '<g>' + tile(0, instrument) + tile(0, null, 'topology') + tile(0, null, 'current') + '</g>' +
    tile(1, historyDial, 'history') + tile(2, comparisonFrame, 'compare') + tile(3, probeFrame, 'probes') +
    tile(4,hourDial) + tile(5,renewalDial)
}

function smallRings() {
  return tiles.slice(6).map(({x,y,s,at,end}) => {
    const ring = s*.39 > 2.5 ? ringAt(s*.39,at+.05,.4,.3,.6) + appear(dot([0,0],.9,.5),at+.3) : ''
    const eye = end ? group(end[0]-x,end[1]-y,ringAt(2.6,2.95,.4,1,.8),'class="eye" opacity=".7"') : ''
    return group(x,y,ring+eye)
  }).join('')
}

function detailFrame() {
  const {x,y,s} = tiles[0]
  const r = s*.424
  const rim = compass(r,.1,1.2,.9,null,1.1) +
    '<g transform="rotate(180)">'+compass(r*1.035,.7,.9,.28,null,.6)+compass(r*.933,.8,1,.38,null,.7)+'</g>' +
    sweep('fine',r*1.05,`<g class="spin">${path(ticks(r*1.006,r*1.029,180),.22,.55)}</g>`,1.1,1)
  return group(x,y,rim,'data-panel="core" data-tile="0"')
}

function drawFrames(detail) {
  lettering.clear()
  const {x,y} = tiles[0]
  sheet.querySelector('#scene').innerHTML = (detail ? `<g id="detail">${detailFrame()}</g>` :
    `<g id="overview">${overviewDrawing()}</g>`) +
    group(x,y,repeat(4,() => '<g></g>'),'id="corners"') + '<g id="note"></g>'
}

let paperStart, backgroundFrame
function drawPaper(detail) {
  const {width,height} = sheet.getBoundingClientRect()
  sheet.innerHTML = '<g id="paper">'+paper(width,height)+'</g><g id="scene"></g>'
  sheet.querySelector('#rings').innerHTML = smallRings()
  drawFrames(detail)
  printLabels(sheet)
  startBackground()
  paperStart = performance.now()
  cancelAnimationFrame(backgroundFrame)
  if (!reduced.matches) {
    function paint(timestamp) {
      if (printing) drawLetters(timestamp)
      lightSpirals((timestamp-paperStart)/1000)
      backgroundFrame = requestAnimationFrame(paint)
    }
    backgroundFrame = requestAnimationFrame(paint)
  }
}

const requestedNode = () => location.hash.match(/^#\/node\/([a-zA-Z0-9_.:-]+)$/)?.[1]
paperStyle.then(()=>drawPaper(!!requestedNode()))
