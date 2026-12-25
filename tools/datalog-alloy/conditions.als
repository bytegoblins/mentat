// Conditions in brackets, and the helper rules that the engine makes of them:
//
//   tools/limit.sh java -jar alloy.jar exec -o OUT tools/datalog-alloy/conditions.als
//
// `expect 0`: both mean the same in all databases of this size. `expect 1`: a translation that
// looks right and isn't, for which Alloy must find a database.
module conditions

sig Thing {}
// A row of k(x, y?) is in `has`, and its value in `val`, if it isn't null.
one sig Db {
  p, q, r, stat, has: set Thing,
  e, f, pair, val: Thing -> Thing,
  better: Thing -> Thing -> Thing
}
fact { all x: Thing | lone Db.val[x] and (some Db.val[x] implies x in Db.has) }

// ---- p(X), not (e(X, W), q(W))
fun unstaffed: set Thing { { x: Db.p | no w: Thing | x->w in Db.e and w in Db.q } }
// h(X) :- e(X, W), q(W).
fun h: set Thing { { x: Thing | some w: Thing | x->w in Db.e and w in Db.q } }
assert OneWitness { unstaffed = Db.p - h }
check OneWitness for 5 expect 0
// Each part alone: somebody is assigned, and somebody is certified.
assert PartsAlone { unstaffed = { x: Db.p | no x.(Db.e) or no Db.q } }
check PartsAlone for 5 expect 1

// ---- pair(P, Q), not (stat(S), not better(P, Q, S))
fun wins: Thing -> Thing {
  { p, q: Thing | p->q in Db.pair and no s: Db.stat | p->q->s not in Db.better }
}
// miss(P, Q) :- D(P, Q), stat(S), not better(P, Q, S), where D gives P and Q their values.
fun miss[d: Thing -> Thing]: Thing -> Thing {
  { p, q: Thing | p->q in d and some s: Db.stat | p->q->s not in Db.better }
}
assert WithOuterPairs { wins = Db.pair - miss[Db.pair] }
check WithOuterPairs for 4 expect 0
// More pairs than needed do no harm, so any one condition that gives the names will do.
assert WithMorePairs { all d: Thing -> Thing | Db.pair in d implies wins = Db.pair - miss[d] }
check WithMorePairs for 3 expect 0
// Only pairs for which something is known: one that nobody knows would win.
assert WithKnownPairs { wins = Db.pair - miss[Db.better.Thing] }
check WithKnownPairs for 4 expect 1

// ---- p(X), (q(X), e(X, Y) or r(X), f(X, Y))
fun either: Thing -> Thing {
  { x, y: Thing | x in Db.p and ((x in Db.q and x->y in Db.e) or (x in Db.r and x->y in Db.f)) }
}
// o(X, Y) :- q(X), e(X, Y).   o(X, Y) :- r(X), f(X, Y).
fun o: Thing -> Thing { (Db.q <: Db.e) + (Db.r <: Db.f) }
assert TwoRules { either = Db.p <: o }
check TwoRules for 5 expect 0
// It isn't two answers if both hold. So a sum over it isn't the sum over both.
assert EachSideCounts { #either = plus[#(Db.p <: Db.q <: Db.e), #(Db.p <: Db.r <: Db.f)] }
check EachSideCounts for 4 but 6 Int expect 1

// ---- not (A or B), and what stands outside
assert Neither {
  { x: Db.p | not (x in Db.q or some x.(Db.e)) } = (Db.p - Db.q) - (Db.e).Thing
}
check Neither for 5 expect 0
// With a name of its own, "not both" isn't "one of them not".
assert NotBoth {
  unstaffed = { x: Db.p | some w: Thing | x->w not in Db.e or w not in Db.q }
}
check NotBoth for 5 expect 1

// ---- Null. For p(X): not (k(X, _)), not (k(X, null)), not (k(X, Y))
fun noRow: set Thing { { x: Db.p | x not in Db.has } }
fun noNull: set Thing { { x: Db.p | not (x in Db.has and no Db.val[x]) } }
fun noValue: set Thing { { x: Db.p | no y: Thing | x->y in Db.val } }
assert Nulls { noRow in noNull and noRow in noValue and noNull & noValue = noRow }
check Nulls for 5 expect 0
assert NullIsNoRow { noRow = noValue }
check NullIsNoRow for 5 expect 1

// ---- Taking along the condition that gives X its value, with `_` for its other names
// k(X, Y), not (e(X, W), q(W)): the helper reads k(X, _), so more rows than the caller.
assert OtherNamesDontMatter {
  let caller = { x, y: Thing | x->y in Db.val and no w: Db.q | x->w in Db.e },
      with = { x: Db.has | some w: Db.q | x->w in Db.e } |
    caller = { x, y: Thing | x->y in Db.val and x not in with }
}
check OtherNamesDontMatter for 5 expect 0

// So that none of this holds just because there is nothing.
run Something { some unstaffed and some h and some wins and some either and some noRow
  and some Db.p & Db.has and some Db.has - Db.val.Thing } for 4 expect 1
