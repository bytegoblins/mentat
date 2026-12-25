module recursion

// A fixed atom names each integer even when it has no adjacent edges.
// No acyclicity assumption. Strict closure includes (x,x) precisely on cycles.
abstract sig Node {}
one sig A, B, C, D extends Node {}
one sig Case {
  oldEdge, edge, oldPath, path: Node -> Node,
  src, dst: one Node,
  remove: lone Node
}

fun edit: Node -> Node { Case.src -> Case.dst }
fact Result {
  Case.remove in A
  some Case.remove implies edit in Case.oldEdge
  Case.edge = (some Case.remove => Case.oldEdge - edit else Case.oldEdge + edit)
  Case.oldPath = ^(Case.oldEdge)
  Case.path = ^(Case.edge)
}

// Enumerate all labelled starts, all inserts (including repeats) and
// deletions of present pairs. C and D are isolated in this command.
run Small {
  Case.oldEdge in (A+B) -> (A+B)
  Case.src + Case.dst in A+B
} for 4 expect 1

pred change[old: Node -> Node, p: Node -> Node] {
  Case.oldEdge = old
  edit = p
}
run Bridge {
  change[A->B + B->C + C->D, B->C]
  some Case.remove
  A->D not in Case.path
} for 4 expect 1
run Diamond {
  change[A->B + A->C + B->D + C->D, B->D]
  some Case.remove
  A->D in Case.path
} for 4 expect 1
run LoseSupport {
  change[A->B + B->C + C->B + C->D, A->B]
  some Case.remove
  no A.(Case.path)
  B->B in Case.path
} for 4 expect 1
run Join {
  change[A->B + C->D, B->C]
  no Case.remove
  A->D in Case.path
} for 4 expect 1
run Repeat {
  change[A->B + B->C + C->D, B->C]
  no Case.remove
} for 4 expect 1
run CloseCycle {
  change[A->B + B->C + C->D, D->A]
  no Case.remove
  Case.path = Node -> Node
} for 4 expect 1
run OpenCycle {
  change[A->B + B->C + C->D + D->A, D->A]
  some Case.remove
  no iden & Case.path
} for 4 expect 1

// Let Alloy choose two more distinguishing inputs. An old result can
// remain a fixed point even when it is no longer the least fixed point.
assert LocalSupport {
  (some Case.remove and Case.oldPath = Case.edge + (Case.oldPath).(Case.edge))
    implies Case.oldPath = Case.path
}
check LocalSupport for 4 expect 1

// Using only new tuples in both recursive atoms misses length-three paths.
assert DeltaOnly {
  let e = Case.edge, d = e.e - e |
    (d.d in e + d) implies e + d = Case.path
}
check DeltaOnly for 4 expect 1
