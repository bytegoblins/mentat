module permissions

// Each field in Bits is a bit plane of the packed state. Absence encodes zero.
abstract sig Right {}
one sig Read, Write, Execute extends Right {}
sig User {}
one sig DB {
  inherits: User -> User,
  grants: User -> Right,
  a,b,c: set Right
}
fun merge[x,y: set Right]: set Right { x + y }
fun step[known, direct: set User]: set User {
  known + direct + (DB.inherits).known
}
fun holders[r: Right]: set User {
  let direct = (DB.grants).r |
    step[step[step[step[none, direct], direct], direct], direct]
}
fun decoded: User -> Right {
  holders[Read]->Read + holders[Write]->Write + holders[Execute]->Execute
}
fun effective: User -> Right { (*(DB.inherits)).(DB.grants) }
run TwoGrants { DB.a = Read and DB.b = Write } for 4 expect 1
run Cycle { some iden & ^(DB.inherits) and some DB.grants and some DB.inherits - iden } for 4 expect 1
run Diamond {
  some disj a,b,c,d: User {
    DB.inherits = a->b + a->c + b->d + c->d + d->a
    DB.grants = a->Read + b->Write + d->Execute
  }
} for 4 expect 1
assert Laws {
  let a = DB.a, b = DB.b, c = DB.c {
    merge[a,a] = a
    merge[a,b] = merge[b,a]
    merge[merge[a,b],c] = merge[a,merge[b,c]]
  }
}
check Laws for 4 expect 0
assert Agreement { decoded = effective }
check Agreement for 4 expect 0
assert NoInheritance { DB.grants = effective }
check NoInheritance for 4 expect 1
// Highest differing bit decides numeric max. Omitting lower bits violates union.
fun numericMax[x,y: set Right]: set Right {
  let d = (x - y) + (y - x) |
  let high = (Execute in d => Execute else (Write in d => Write else Read)) |
    (high in x => x else y)
}
assert MaxLaws {
  let a = DB.a, b = DB.b, c = DB.c {
    numericMax[a,a] = a
    numericMax[a,b] = numericMax[b,a]
    numericMax[numericMax[a,b],c] = numericMax[a,numericMax[b,c]]
  }
}
check MaxLaws for 4 expect 0
assert MaxMeansUnion { numericMax[DB.a,DB.b] = DB.a + DB.b }
check MaxMeansUnion for 4 expect 1
