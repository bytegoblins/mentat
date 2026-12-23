#!/usr/bin/env python3
"""Write g.db: edge lists for the fixpoint experiments, and reference answers.

Usage: gen_graph.py OUT_DB
  chain(x,y)     a 1000-node line
  edge(x,y,w)    a random cyclic digraph: 100k nodes, 300k edges, weights 1..10
"""
import heapq
import random
import sqlite3
import sys
from collections import defaultdict

d = sqlite3.connect(sys.argv[1])
d.executescript("""
CREATE TABLE chain(x INTEGER NOT NULL, y INTEGER NOT NULL, UNIQUE(x, y));
CREATE TABLE edge(x INTEGER NOT NULL, y INTEGER NOT NULL, w INTEGER NOT NULL, UNIQUE(x, y, w));
CREATE INDEX edge_y ON edge(y, x, w);""")
d.executemany("insert into chain values (?, ?)", [(i, i + 1) for i in range(1, 1000)])
random.seed(1)
E = sorted({(random.randint(1, 100000), random.randint(1, 100000), random.randint(1, 10)) for _ in range(300000)})
d.executemany("insert into edge values (?, ?, ?)", E)
d.commit()
adj = defaultdict(list)
for x, y, w in E:
    adj[x].append((y, w))
dist, q = {1: 0}, [(0, 1)]
while q:
    c, x = heapq.heappop(q)
    if c > dist[x]:
        continue
    for y, w in adj[x]:
        if c + w < dist.get(y, 1 << 60):
            dist[y] = c + w
            heapq.heappush(q, (c + w, y))
par = list(range(100001))
def root(a):
    while par[a] != a:
        par[a] = par[par[a]]
        a = par[a]
    return a
for x, y, _ in E:
    a, b = root(x), root(y)
    par[max(a, b)] = min(a, b)
nodes = {n for x, y, _ in E for n in (x, y)}
print(f"reference: reach(1)={len(dist)} sum(dist)={sum(dist.values())} "
      f"components={len({root(n) for n in nodes})} sum(label)={sum(root(n) for n in nodes)}")
