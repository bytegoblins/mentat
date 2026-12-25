module transactions

abstract sig Node {}
one sig A, B, C extends Node {}
one sig Case {
  beforeEdges, candidate, visible, candidatePath, visiblePath: Node -> Node,
  src, dst: one Node,
  accepted: lone Node
}

fact Toggle {
  let e = Case.beforeEdges, p = Case.src -> Case.dst {
    no iden & ^e
    Case.candidate = (e - p) + (p - e)
    Case.candidatePath = ^(Case.candidate)
    // The singleton A represents true. No atom represents false.
    Case.accepted = (no iden & Case.candidatePath => A else none)
    Case.visible = (some Case.accepted => Case.candidate else e)
    Case.visiblePath = ^(Case.visible)
  }
}

run Cases {} for 3 expect 1
run Insert { some Case.accepted and some Case.candidate - Case.beforeEdges } for 3 expect 1
run Delete { some Case.accepted and some Case.beforeEdges - Case.candidate } for 3 expect 1
run SelfLoop { Case.src = Case.dst and no Case.accepted } for 3 expect 1
run LongReturn { no Case.accepted and Case.dst -> Case.src in (Case.beforeEdges).(Case.beforeEdges) } for 3 expect 1

// A faulty shortcut forgets the zero-length return path for a self-loop.
assert StrictReturn {
  some Case.accepted iff Case.dst -> Case.src not in ^(Case.beforeEdges)
}
check StrictReturn for 3 expect 1
