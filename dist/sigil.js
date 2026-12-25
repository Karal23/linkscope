// The same node keeps its signature on the dashboard and in the editor.
'use strict'

function epicycleTerms(id, radius) {
  let hash = 2166136261
  for (const ch of id) hash = Math.imul(hash ^ ch.codePointAt(0), 16777619) >>> 0
  const order = 4 + (hash >>> 8) % 5
  const b = .25 + (hash & 255) / 3000
  return [[radius*.55,1],[radius*b,1-order],[radius*(.45-b),1+order]]
}

function epicyclePoint(terms, t) {
  let x = 0, y = 0
  for (const [r,n] of terms) {
    x += r*Math.sin(n*t)
    y -= r*Math.cos(n*t)
  }
  return [x,y]
}

function epicycleCurve(terms, steps, lengths) {
  let d = '', last
  for (let i = 0; i < steps; i++) {
    const p = epicyclePoint(terms, 2*Math.PI*i/steps)
    if (lengths) lengths.push(i ? lengths[i-1]+Math.hypot(p[0]-last[0],p[1]-last[1]) : 0)
    d += (i ? 'L' : 'M') + p[0].toFixed(3) + ',' + p[1].toFixed(3)
    last = p
  }
  if (lengths) {
    const first = epicyclePoint(terms,0)
    lengths.push(lengths.at(-1)+Math.hypot(first[0]-last[0],first[1]-last[1]))
  }
  return d + 'Z'
}

function epicyclePath(id, radius, steps = 900) {
  return epicycleCurve(epicycleTerms(id,radius),steps)
}
