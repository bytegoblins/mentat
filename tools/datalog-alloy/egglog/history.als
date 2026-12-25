module history

// Fixed-length script over four sources and a unary symbolic function.
// Every ID has an image. Outputs have no independent equality links.
abstract sig Id {}
one sig A,B,C,D extends Id {}
sig Image {}
one sig Source {
  links: Id -> Id,
  f: Id -> one Image
}
fact Fixture {
  all i: Image | one i.~(Source.f)
  Source.links = ~(Source.links)
  no Source.links & iden
  B->C + D->C in Source.links
}
fun removeBC: Id -> Id { Source.links - (B->C + C->B) }
fun removeDC: Id -> Id { removeBC - (D->C + C->D) }
fun undo: Id -> Id { removeDC + (D->C + C->D) }

// Reconsider only the previous component of C after each cut.
fun base: Id -> Id { (Id->Id) & *(Source.links) }
fun repair[prev, remaining: Id -> Id]: Id -> Id {
  let s = C.prev |
    (prev - s->s) + (s <: *(s <: remaining))
}
fun firstCut: Id -> Id { repair[base,removeBC] }
fun secondCut: Id -> Id { repair[firstCut,removeDC] }
fun restored: Id -> Id {
  secondCut + C.secondCut->D.secondCut + D.secondCut->C.secondCut
}
fun images[r: Id -> Id]: Image -> Image { (~(Source.f)).r.(Source.f) }
pred exact[r, edges: Id -> Id] {
  all a,b: Id {
    (a->b in r iff b in a.*edges)
    (a.(Source.f)->b.(Source.f) in images[r] iff b in a.*edges)
  }
}
run TwoPaths { A->B + A->D in Source.links and A->C not in Source.links } for 4 expect 1
run IndependentLink { A->C in Source.links and A->B in Source.links } for 4 expect 1
assert Snapshots {
  exact[firstCut, removeBC]
  exact[secondCut, removeDC]
  exact[restored, undo]
  restored = firstCut
}
check Snapshots for 4 expect 0
assert ImagesNeverSplit { images[firstCut] = images[secondCut] }
check ImagesNeverSplit for 4 expect 1
assert UndoBoth { restored = base }
check UndoBoth for 4 expect 1
