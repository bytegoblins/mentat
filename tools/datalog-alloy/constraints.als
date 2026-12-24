module constraints

// Which changes can break a constraint that held before, and is it enough to look only
// at the changed rows? The code: crates/datalog/src/guard.rs.
//
// Old and New are the facts before and after a transaction. Each constraint has the full
// check, as it is written, and the short one, which starts from the changed rows and reads
// everything else as it is now.

sig Node {}
abstract sig State { edge: Node -> Node, on, job, done: set Node }
one sig Old, New extends State {}

fun came: Node -> Node { New.edge - Old.edge }
fun went: Node -> Node { Old.edge - New.edge }

// ------------------------------------------------------------ the full checks

pred loop[s: State] { some n: Node | n -> n in ^(s.edge) }                 // :- edge+(N, N).
pred joined[s: State] { some x: s.on, y: s.job | x -> y in ^(s.edge) }     // :- on(X), edge+(X, Y), job(Y).
pred undone[s: State] { some s.job - s.done }                              // :- job(I), not done(I).
pred cutOff[s: State] { some x: s.on, y: s.job | x -> y not in ^(s.edge) } // :- on(X), job(Y), not edge+(X, Y).
pred alone[s: State] { some x: s.on | no x.(s.edge) }                      // :- on(X), not edge(X, _).
pred pair[s: State] { some a: s.on, b: Node | a -> b in s.edge and b -> a in s.edge }
pred two[s: State] { some n: Node | not lone n.(s.edge) }                  // count(Y) > 1

// Rules under `not`, with
//   lookup(X) :- edge+(X, A), done(A).
//   busy(X) :- job(X), not done(X).
fun lookup[s: State]: set Node { ^(s.edge).(s.done) }
fun busy[s: State]: set Node { s.job - s.done }
pred lost[s: State] { some s.on - lookup[s] }                              // :- on(X), not lookup(X).
pred idle[s: State] { some s.on - busy[s] }                                // :- on(X), not busy(X).

// ------------------------------------------------------------ the short checks

pred shortLoop { some a, b: Node | a -> b in came and b -> a in *(New.edge) }
pred onCame { some x: New.on - Old.on, y: New.job | x -> y in ^(New.edge) }
pred jobCame { some x: New.on, y: New.job - Old.job | x -> y in ^(New.edge) }
pred edgeCame { some a, b: Node, x: New.on, y: New.job |
  a -> b in came and x -> a in *(New.edge) and b -> y in *(New.edge) }
pred shortUndone { some (New.job - Old.job) - New.done
  or some (Old.done - New.done) & New.job - New.done }
pred shortAlone { some (New.on - Old.on) - (New.edge).Node
  or some a, b: Node | a -> b in went and a in New.on and no a.(New.edge) }
pred shortPair {
  (some a: New.on - Old.on, b: Node | a -> b in New.edge and b -> a in New.edge)
  or (some a: New.on, b: Node | a -> b in came and b -> a in New.edge)
  or (some a: New.on, b: Node | a -> b in New.edge and b -> a in came) }

// What held under `not` before, and doesn't now, had a derivation. Take the first of its
// conditions that is lost: all before it still hold. In a path that is the first lost edge.
pred onLost { some (New.on - Old.on) - lookup[New] }
pred edgeLost { some a, b: Node, x: New.on - lookup[New] | a -> b in went and x -> a in *(New.edge) }
pred doneLost { some y: Old.done - New.done, x: New.on - lookup[New] | x -> y in ^(New.edge) }
pred shortCutOff {
  (some x: New.on - Old.on, y: New.job | x -> y not in ^(New.edge))
  or (some x: New.on, y: New.job - Old.job | x -> y not in ^(New.edge))
  or (some a, b: Node, x: New.on, y: New.job |
        a -> b in went and x -> a in *(New.edge) and x -> y not in ^(New.edge)) }
// Under two `not`s, a row that came.
pred shortIdle { some (New.on - Old.on) - busy[New]
  or some (Old.job - New.job) & (New.on - busy[New])
  or some (New.done - Old.done) & (New.on - busy[New]) }

assert Short {
  not loop[Old] implies (loop[New] iff shortLoop)
  not joined[Old] implies (joined[New] iff (onCame or jobCame or edgeCame))
  not undone[Old] implies (undone[New] iff shortUndone)
  not alone[Old] implies (alone[New] iff shortAlone)
  not pair[Old] implies (pair[New] iff shortPair)
  not lost[Old] implies (lost[New] iff (onLost or edgeLost or doneLost))
  not cutOff[Old] implies (cutOff[New] iff shortCutOff)
  not idle[Old] implies (idle[New] iff shortIdle)
}
check Short for 4 expect 0

// No check at all if only the other kind of change happened.
assert Skip {
  (not loop[Old] and no came) implies not loop[New]
  (not joined[Old] and no came and New.on in Old.on and New.job in Old.job)
    implies not joined[New]
  (not undone[Old] and New.job in Old.job and Old.done in New.done) implies not undone[New]
  (not cutOff[Old] and no went and New.on in Old.on and New.job in Old.job)
    implies not cutOff[New]
  (not alone[Old] and no went and New.on in Old.on) implies not alone[New]
  (not two[Old] and no came) implies not two[New]
}
check Skip for 4 expect 0

// Mistakes, each with a case that it gets wrong.

// Two new edges that close a cycle together: the way back leads over the new ones too.
assert WayBackInOldGraph {
  not loop[Old] implies (loop[New] iff some a, b: Node | a -> b in came and b -> a in *(Old.edge))
}
check WayBackInOldGraph for 4 expect 1

assert OnlyTheFirstAtom { not joined[Old] implies (joined[New] iff onCame) }
check OnlyTheFirstAtom for 4 expect 1

assert OnlyNewRows { not undone[Old] implies (undone[New] iff some (New.job - Old.job) - New.done) }
check OnlyNewRows for 4 expect 1

// An edge that goes can cut a path, though none came.
assert DeletesAreSafe {
  (not cutOff[Old] and no came and New.on in Old.on and New.job in Old.job) implies not cutOff[New]
}
check DeletesAreSafe for 4 expect 1

// Only who had the edge, and not who had a way to it.
assert OnlyAtTheEdge { not lost[Old] implies (lost[New] iff
  (onLost or doneLost or some a, b: Node | a -> b in went and a in New.on - lookup[New])) }
check OnlyAtTheEdge for 4 expect 1

// The rest of the old way need not be there any more.
assert BothPartsStillThere { not lost[Old] implies (lost[New] iff (onLost or doneLost or
  some a, b: Node, x: New.on - lookup[New] |
    a -> b in went and x -> a in *(New.edge) and some b.*(New.edge) & New.done)) }
check BothPartsStillThere for 4 expect 1

// Why it has to be checked in full once: what was broken before stays unseen.
assert NeedNotHaveHeld { loop[New] iff shortLoop }
check NeedNotHaveHeld for 4 expect 1
