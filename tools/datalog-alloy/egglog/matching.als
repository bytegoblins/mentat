module matching

// A new equality invalidates keys, even when the tuple delta is empty.
sig Item {}
one sig Case {
  p,q: set Item,
  links: Item -> Item,
  a,b: one Item
}
fun eq[r: Item -> Item]: Item -> Item { (Item -> Item) & *(r + ~r) }
fun old: Item -> Item { eq[Case.links] }
fun now: Item -> Item { eq[Case.links + Case.a->Case.b] }
fun hits[r: Item -> Item]: set Item {
  { i: Item | some x: Case.p, y: Case.q | i->x in r and x->y in r }
}
fun dirty: set Item { (Case.a + Case.b).old }
fun maintained: set Item {
  hits[old] + ((Case.p & dirty).now & (Case.q & dirty).now)
}
run Bridge { Case.p = Case.a and Case.q = Case.b and Case.a != Case.b and no Case.links } for 4 expect 1
run Unaffected { some (Case.p & Case.q) - dirty } for 4 expect 1
assert Rematch { maintained = hits[now] }
check Rematch for 4 expect 0
assert TupleOnly { hits[old] = hits[now] }
check TupleOnly for 4 expect 1
assert EndpointsOnly {
  let d = Case.a + Case.b |
    hits[old] + ((Case.p & d).now & (Case.q & d).now) = hits[now]
}
check EndpointsOnly for 4 expect 1
// Completion requires all newly enabled matches, independently of scheduler flags.
assert PrematureDone { (no hits[old] and no (Case.p & Case.q)) implies no hits[now] }
check PrematureDone for 4 expect 1
