//! Topology layout. A card and a waypoint both occupy one slot in a column.
//! Indices below nodes.len() refer to cards, larger indices to waypoints.

use super::{id, text};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

fn orient(nodes: &[Value], edges: &mut [(usize, usize)], links: &mut [Value]) {
    let count = nodes.len();
    let mut pointed = vec![false; count];
    let mut outgoing = vec![Vec::new(); count];
    for (i, &(a, b)) in edges.iter().enumerate() {
        outgoing[a].push((b, i));
        pointed[b] = true;
        links[i]["flipped"] = json!(false);
    }
    // Prefer roots and route entries. A back edge closes a cycle, so draw it backwards.
    let roots = (0..count)
        .filter(|&i| !pointed[i])
        .chain((0..count).filter(|&i| nodes[i]["routed"] == true))
        .chain(0..count);
    let mut visited = vec![false; count];
    let mut open = vec![false; count];
    for root in roots {
        if visited[root] {
            continue;
        }
        visited[root] = true;
        open[root] = true;
        let mut stack = vec![(root, outgoing[root].iter())];
        while let Some((a, pending)) = stack.last_mut() {
            if let Some(&(b, i)) = pending.next() {
                if open[b] {
                    edges[i] = (b, *a);
                    links[i]["flipped"] = json!(true);
                } else if !visited[b] {
                    visited[b] = true;
                    open[b] = true;
                    stack.push((b, outgoing[b].iter()));
                }
            } else {
                open[*a] = false;
                stack.pop();
            }
        }
    }
}

fn place(slots: &[usize], rows: &mut [f64]) {
    for (i, &k) in slots.iter().enumerate() {
        rows[k] = (i as f64 + 0.5) / slots.len() as f64;
    }
}

fn centre(k: usize, near: &[Vec<usize>], rows: &[f64]) -> f64 {
    if near[k].is_empty() {
        rows[k]
    } else {
        near[k].iter().map(|&i| rows[i]).sum::<super::Sum>().total() / near[k].len() as f64
    }
}

fn crossings(cols: &[Vec<usize>], out: &[Vec<usize>], rows: &[f64]) -> usize {
    let mut cost = 0;
    for col in cols {
        for (i, &a) in col.iter().enumerate() {
            for &b in &col[i + 1..] {
                for &left in &out[a] {
                    cost += out[b]
                        .iter()
                        .filter(|&&right| rows[left] > rows[right])
                        .count();
                }
            }
        }
    }
    cost
}

fn swap_neighbours(
    cols: &mut [Vec<usize>],
    incoming: &[Vec<usize>],
    outgoing: &[Vec<usize>],
    rows: &mut [f64],
) {
    for _ in 0..50 {
        let mut changed = false;
        for col in &mut *cols {
            for i in 1..col.len() {
                let (upper, lower) = (col[i - 1], col[i]);
                let mut gain = 0;
                for adj in [incoming, outgoing] {
                    for &a in &adj[upper] {
                        for &b in &adj[lower] {
                            gain += rows[a].total_cmp(&rows[b]) as i32;
                        }
                    }
                }
                if gain > 0 {
                    col.swap(i - 1, i);
                    rows.swap(upper, lower);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
}

fn arrange(cols: &mut [Vec<usize>], incoming: &[Vec<usize>], outgoing: &[Vec<usize>]) -> Vec<f64> {
    let mut rows = vec![0.5; incoming.len()];
    let sort = |col: &mut Vec<usize>, adj: &[Vec<usize>], rows: &mut [f64]| {
        col.sort_by(|&a, &b| centre(a, adj, rows).total_cmp(&centre(b, adj, rows)));
        place(col, rows);
    };
    for col in &mut *cols {
        sort(col, incoming, &mut rows);
    }
    let mut best = cols.to_owned();
    let mut cost = crossings(cols, outgoing, &rows);
    // Alternate backwards and forwards sweeps, preserving the first order in a tie.
    for pass in 0..=16 {
        if cost == 0 {
            break;
        }
        if pass % 2 == 1 {
            for col in cols.iter_mut().rev().skip(1) {
                sort(col, outgoing, &mut rows);
            }
        } else if pass > 0 {
            for col in cols.iter_mut().skip(1) {
                sort(col, incoming, &mut rows);
            }
        }
        swap_neighbours(cols, incoming, outgoing, &mut rows);
        let found = crossings(cols, outgoing, &rows);
        if found < cost {
            cost = found;
            best.clone_from_slice(cols);
        }
    }
    let anchor = (0..cols.len())
        .rev()
        .max_by_key(|&i| best[i].len())
        .unwrap();
    let spacing = 1.0 / best[anchor].len() as f64;
    for col in &best {
        place(col, &mut rows);
    }
    for i in (0..anchor).rev().chain(anchor + 1..best.len()) {
        let adjacent = if i < anchor { outgoing } else { incoming };
        let mut lo = spacing / 2.0;
        for &k in &best[i] {
            rows[k] = centre(k, adjacent, &rows).max(lo);
            lo = rows[k] + spacing;
        }
        let mut hi = 1.0 - spacing / 2.0;
        for &k in best[i].iter().rev() {
            rows[k] = rows[k].min(hi);
            hi = rows[k] - spacing;
        }
    }
    rows
}

/// Each dynamic visitor connects from column zero. Reserve lanes in session order.
pub(super) fn layout(nodes: &mut [Value], links: &mut [Value], entries: &[&str]) -> Vec<Value> {
    let n = nodes.len();
    let indices: HashMap<_, _> = nodes.iter().enumerate().map(|(i, v)| (id(v), i)).collect();
    let mut edges: Vec<_> = links
        .iter()
        .map(|l| (indices[text(&l["from"])], indices[text(&l["to"])]))
        .collect();
    let entries: Vec<_> = entries.iter().map(|k| indices[k]).collect();
    orient(nodes, &mut edges, links);
    let mut indegree = vec![0; n];
    let mut children = vec![Vec::new(); n];
    let mut linked = vec![false; n];
    for &(a, b) in &edges {
        children[a].push(b);
        indegree[b] += 1;
        linked[a] = true;
        linked[b] = true;
    }
    let mut depth = vec![0; n];
    let mut queue: VecDeque<_> = (0..n).filter(|&i| indegree[i] == 0).collect();
    while let Some(a) = queue.pop_front() {
        for &b in &children[a] {
            depth[b] = depth[b].max(depth[a] + 1);
            indegree[b] -= 1;
            if indegree[b] == 0 {
                queue.push_back(b);
            }
        }
    }
    let mut columns = vec![Vec::new(); depth.iter().max().copied().unwrap_or(0) + 1];
    for (i, node) in nodes.iter_mut().enumerate() {
        node["col"] = json!(depth[i] + 1);
        if linked[i] || node["routed"] == true {
            columns[depth[i]].push(i);
        }
    }
    if columns[0].is_empty() {
        return vec![];
    }

    let mut incoming = vec![Vec::new(); n];
    let mut outgoing = vec![Vec::new(); n];
    let mut paths = Vec::new();
    let endpoints = edges
        .iter()
        .map(|&(a, b)| (Some(a), b))
        .chain(entries.iter().map(|&b| (None, b)));
    for (mut prev, target) in endpoints {
        let mut via = Vec::new();
        let start = prev.map_or(0, |i| depth[i] + 1);
        for (col, slots) in columns
            .iter_mut()
            .enumerate()
            .take(depth[target] + 1)
            .skip(start)
        {
            let current = if col == depth[target] {
                target
            } else {
                let slot = depth.len();
                depth.push(col);
                slots.push(slot);
                incoming.push(Vec::new());
                outgoing.push(Vec::new());
                via.push(slot);
                slot
            };
            if let Some(k) = prev {
                outgoing[k].push(current);
                incoming[current].push(k);
            }
            prev = Some(current);
        }
        paths.push(via);
    }
    let rows = arrange(&mut columns, &incoming, &outgoing);
    for col in columns {
        for k in col {
            if k < n {
                nodes[k]["row"] = json!(rows[k]);
            }
        }
    }
    let mut vias = paths.iter().map(|path| {
        Value::Array(
            path.iter()
                .map(|&k| json!({"col":depth[k]+1,"row":rows[k]}))
                .collect(),
        )
    });
    for link in links {
        link["via"] = vias.next().unwrap();
    }
    vias.collect()
}

/// Space the ends of lines on each card and bow parallel lines apart.
pub(super) fn ports(nodes: &[Value], links: &mut [Value]) {
    let positions: HashMap<_, _> = nodes
        .iter()
        .map(|n| (id(n), n["row"].as_f64().unwrap_or(0.5)))
        .collect();
    let mut groups = [HashMap::new(), HashMap::new()];
    let mut pairs = HashMap::new();
    for (i, link) in links.iter_mut().enumerate() {
        let mut a = text(&link["from"]);
        let mut b = text(&link["to"]);
        if link["flipped"] == true {
            std::mem::swap(&mut a, &mut b);
        }
        let via = link["via"].as_array().unwrap();
        let left = via
            .first()
            .map_or(positions[b], |p| p["row"].as_f64().unwrap());
        let right = via
            .last()
            .map_or(positions[a], |p| p["row"].as_f64().unwrap());
        groups[0]
            .entry(a.to_owned())
            .or_insert_with(Vec::new)
            .push((i, left));
        groups[1]
            .entry(b.to_owned())
            .or_insert_with(Vec::new)
            .push((i, right));
        if via.is_empty() {
            pairs
                .entry((a.to_owned(), b.to_owned()))
                .or_insert_with(Vec::new)
                .push(i);
        }
        link["ports"] = json!([0, 0]);
        link["bundle"] = json!(0);
    }
    for (end, groups) in groups.iter_mut().enumerate() {
        for group in groups.values_mut() {
            group.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (i, &(index, _)) in group.iter().enumerate() {
                links[index]["ports"][end] =
                    json!((i as f64 - (group.len() - 1) as f64 / 2.) * 10.);
            }
        }
    }
    for group in pairs.values() {
        for (i, &index) in group.iter().enumerate() {
            links[index]["bundle"] = json!(i as f64 - (group.len() - 1) as f64 / 2.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loop_returns_to_entry_on_its_own_lane() {
        let mut nodes = [
            json!({"id":"b"}),
            json!({"id":"c"}),
            json!({"id":"a","routed":true}),
        ];
        let mut links = [
            json!({"from":"b","to":"c"}),
            json!({"from":"c","to":"a"}),
            json!({"from":"a","to":"b"}),
        ];
        let lanes = layout(&mut nodes, &mut links, &["c", "c"]);
        assert_eq!(nodes[2]["col"], 1);
        assert_eq!(nodes[1]["col"], 3);
        assert_eq!(links[1]["flipped"], true);
        assert_eq!(links[1]["via"][0]["col"], 2);
        assert_ne!(lanes[0][0]["row"], lanes[1][0]["row"]);
        assert_ne!(lanes[0][1]["row"], nodes[0]["row"]);
    }

    #[test]
    fn parallel_links_and_return_link_have_distinct_offsets() {
        let mut nodes = [json!({"id":"a"}), json!({"id":"b"})];
        let mut links = [
            json!({"from":"a","to":"b"}),
            json!({"from":"b","to":"a"}),
            json!({"from":"a","to":"b"}),
        ];
        layout(&mut nodes, &mut links, &[]);
        ports(&nodes, &mut links);
        assert_eq!(links[1]["flipped"], true);
        assert_eq!(links.map(|l| l["bundle"].as_f64().unwrap()), [-1., 0., 1.]);
    }
}
