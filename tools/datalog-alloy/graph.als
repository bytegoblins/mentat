module graph

// A binary set, one edit and one bound destination. Nodes may be isolated.
sig Node { edge: set Node }
one sig Edit { src, dst: one Node }

fun pair: Node -> Node { Edit.src -> Edit.dst }
fun through: Node -> Node { ((*edge).(Edit.src)) -> ((Edit.dst).(*edge)) }

assert Insert {
  ^(edge + pair) = ^edge + through
}
check Insert for 4 expect 0

// Negative control. Adding only the new edge misses longer paths.
assert InsertOnly {
  ^(edge + pair) = ^edge + pair
}
check InsertOnly for 4 expect 1

// DRed specialized to p(x,z) :- p(x,y), edge(y,z).
// Every old path via a removed edge is suspect, even with alternate proofs.
fun remaining: Node -> Node { edge - pair }
fun lost: Node -> Node { ^edge & through }
fun kept: Node -> Node { ^edge - lost }
fun seeds: Node -> Node { lost & (remaining + kept.remaining) }
assert Repair {
  pair in edge implies kept + seeds.(*remaining) = ^remaining
}
check Repair for 4 expect 0

// Negative control. Overdeletion without rederivation.
assert KeepOnly {
  pair in edge implies kept = ^remaining
}
check KeepOnly for 4 expect 1

// Walk backwards from the requested destination and apply the base arm.
// Zero backwards steps are needed even though the answer is strict closure.
assert BoundDestination {
  (Edit.dst).(*(~edge)).(~edge) = (^edge).(Edit.dst)
}
check BoundDestination for 4 expect 0

assert SkipZero {
  (Edit.dst).(^(~edge)).(~edge) = (^edge).(Edit.dst)
}
check SkipZero for 4 expect 1

// A fixed point need not be the least one. Even after deletion, every
// obsolete tuple might still appear to have a derivation from the old result.
assert LocalSupport {
  (pair in edge and ^edge = remaining + (^edge).remaining)
    implies ^edge = ^remaining
}
check LocalSupport for 4 expect 1

// Binary fragment of one_step. On <=4 nodes every reachable pair has a
// nonempty witness of length <=4 (including a shortest cycle to oneself).
fun nonlinear[r: Node -> Node]: Node -> Node { r + r.r }
fun linear[r: Node -> Node]: Node -> Node { r + r.edge }
assert Linearize {
  nonlinear[nonlinear[edge]] = ^edge
  linear[linear[linear[edge]]] = ^edge
}
check Linearize for 4 expect 0

// Reading only delta on BOTH sides can stall after finding length-two paths.
assert DeltaOnly {
  let d = edge.edge - edge |
    (d.d in edge + d) implies edge + d = ^edge
}
check DeltaOnly for 4 expect 1
