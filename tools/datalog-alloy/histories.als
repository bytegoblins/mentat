module histories

// Named atoms preserve the IDs used by the adapter. Each pet exists at T1.
// Both DELETE calls must do work so the transaction numbers stay fixed.
abstract sig Person {}
one sig A, B extends Person {}
abstract sig End {}
one sig At2, At3, Survives extends End {}
abstract sig Pet { owner: one Person, ends: one End }
one sig X, Y, Z extends Pet {}

pred schedule {
  some ends.At2
  some ends.At3
}

// Logical snapshots after dropping pet ID. No physical branches or SQL here.
one sig Expected { t1, t2, t3: set Person }
fact Projection {
  Expected.t1 = Pet.owner
  Expected.t2 = (Pet - ends.At2).owner
  Expected.t3 = (ends.Survives).owner
}

run Cases { schedule } for 3 expect 1
