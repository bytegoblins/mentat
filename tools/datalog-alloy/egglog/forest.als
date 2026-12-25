module forest

// Predecessor may be any valid forest representing the assertions.
sig Item {}
one sig Case {
  links: Item -> Item,
  parent: Item -> one Item,
  a,b: one Item
}
fun expected[r: Item -> Item]: Item -> Item { (Item -> Item) & *(r + ~r) }
fun roots[p: Item -> Item]: Item -> Item { (*p).(p & iden) }
fun partition[p: Item -> Item]: Item -> Item { roots[p].~(roots[p]) }
pred valid[p: Item -> Item] {
  all x: Item | one x.p and one x.(roots[p])
}
pred beforeUnion {
  valid[Case.parent]
  partition[Case.parent] = expected[Case.links]
}
fun attach[p: Item -> Item, a,b: Item]: Item -> Item {
  p ++ (a.(roots[p]) -> b.(roots[p]))
}
fun updated: Item -> Item { attach[Case.parent,Case.a,Case.b] }
fun afterLinks: Item -> Item { Case.links + Case.a->Case.b }
run Separate { beforeUnion and Case.a->Case.b not in expected[Case.links] and Case.a.(Case.parent) != Case.a } for 4 expect 1
run AlreadyTogether { beforeUnion and Case.a != Case.b and Case.a->Case.b in expected[Case.links] } for 4 expect 1
assert Initial { let p = iden & (Item -> Item) | valid[p] and partition[p] = p }
check Initial for 4 expect 0
assert UnionStep { beforeUnion implies (valid[updated] and partition[updated] = expected[afterLinks]) }
check UnionStep for 4 expect 0
assert Compression { beforeUnion implies (valid[roots[Case.parent]] and partition[roots[Case.parent]] = expected[Case.links]) }
check Compression for 4 expect 0
assert Repeated { beforeUnion implies attach[updated,Case.a,Case.b] = updated }
check Repeated for 4 expect 0
assert ReverseOrder {
  beforeUnion implies partition[updated] = partition[attach[Case.parent,Case.b,Case.a]]
}
check ReverseOrder for 4 expect 0
assert WrongAttachment {
  (beforeUnion and Case.a->Case.b not in expected[Case.links]) implies
    partition[Case.parent ++ (Case.a -> Case.b)] = expected[afterLinks]
}
check WrongAttachment for 4 expect 1
