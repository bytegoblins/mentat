module retraction

// Symmetric source links. A removal deletes one undirected assertion.
// Recompute only the old component containing the edited edge.
sig Item {}
one sig History {
  original: Item -> Item,
  a,b,c,d: one Item,
  edge: Item -> Item
}
fact Source {
  History.original = ~(History.original)
  no iden & History.original
  History.a->History.b in History.original
}
fun eq[r: Item -> Item]: Item -> Item { (Item -> Item) & *(r + ~r) }
fun cut[a,b: Item]: Item -> Item { a->b + b->a }
fun removed: Item -> Item { cut[History.a,History.b] }
fun tentative: Item -> Item { History.original - removed }
fun prior: Item -> Item { eq[History.original] }
fun touched: set Item { History.a.prior }
fun patch: Item -> Item {
  (prior - (touched -> touched)) + (touched <: *(touched <: tentative))
}
pred diamond {
  let a = History.a, b = History.b, c = History.c, d = History.d {
    disj[a,b,c,d]
    History.original = cut[a,b] + cut[b,c] + cut[c,d] + cut[d,a]
  }
}
run Redundant { diamond } for 4 expect 1
run LastSupport { History.original = removed } for 4 expect 1
run Unrelated { some History.original - (touched -> touched) } for 4 expect 1
assert Recompute { patch = eq[tentative] }
check Recompute for 5 expect 0
assert DropPairOnly { prior - removed = eq[tentative] }
check DropPairOnly for 4 expect 1
assert KeepOld { prior = eq[tentative] }
check KeepOld for 4 expect 1
assert TwoRemovals {
  diamond implies
    (History.a->History.b in patch and
     History.a->History.b not in eq[tentative - cut[History.b,History.c]])
}
check TwoRemovals for 4 expect 0

// A hypothetical scoped denial forbids a friendship between equivalent persons.
// Original snapshot is valid. Insertion may introduce a violation without changing edge.
fun candidate: Item -> Item { History.original + cut[History.c,History.d] }
pred allowed { no History.edge & eq[candidate] }
pred acceptFast {
  let x = History.c.prior, y = History.d.prior |
    no History.edge & (x->y + y->x)
}
pred clean { no History.edge & prior }
fun visible: Item -> Item { acceptFast => candidate else History.original }
run Attempt { clean and History.c != History.d and some History.edge } for 4 expect 1
run LegalEdit { clean and allowed and candidate != History.original } for 4 expect 1
run Refusal { clean and not allowed } for 4 expect 1
assert Decision { clean implies (acceptFast iff allowed) }
check Decision for 4 expect 0
assert Publication { clean implies visible = (allowed => candidate else History.original) }
check Publication for 4 expect 0
assert IgnoreIdentity { clean implies allowed }
check IgnoreIdentity for 4 expect 1
assert LeakOnRefusal { (clean and not allowed) implies eq[candidate] = prior }
check LeakOnRefusal for 4 expect 1
