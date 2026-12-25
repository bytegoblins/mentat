module intervals

// Domain -2..2. A present empty interval means contradiction, not missing evidence.
one sig Bounds { lo, hi, lo2, hi2: one Int }
fact Domain { all i: Bounds.lo + Bounds.hi + Bounds.lo2 + Bounds.hi2 | i >= -2 and i <= 2 }
fun members[l,h: Int]: set Int { { i: Int | i >= l and i <= h } }
fun low: Int { Bounds.lo >= Bounds.lo2 => Bounds.lo else Bounds.lo2 }
fun high: Int { Bounds.hi <= Bounds.hi2 => Bounds.hi else Bounds.hi2 }
fun allowed: set Int { members[Bounds.lo,Bounds.hi] & members[Bounds.lo2,Bounds.hi2] }
pred certify { low <= high and (low > 0 or high < 0) }
run Positive { Bounds.lo = 1 and Bounds.hi = 2 and Bounds.lo2 = 0 and Bounds.hi2 = 2 } for 4 Int expect 1
run Crossing { low = -1 and high = 1 } for 4 Int expect 1
run Contradiction { Bounds.lo <= Bounds.hi and Bounds.lo2 <= Bounds.hi2 and low > high } for 4 Int expect 1
assert Intersection { members[low,high] = allowed }
check Intersection for 4 Int expect 0
assert ExactGuard { certify iff (some allowed and 0 not in allowed) }
check ExactGuard for 4 Int expect 0
assert EndpointsSuffice { (low <= high and low != 0 and high != 0) implies 0 not in allowed }
check EndpointsSuffice for 4 Int expect 1
assert SkipEmptyTest {
  (Bounds.lo <= Bounds.hi and Bounds.lo2 <= Bounds.hi2 and (low > 0 or high < 0))
    implies some allowed
}
check SkipEmptyTest for 4 Int expect 1

// Explicit partial x/x table on the five-point domain. Missing result is observable.
fun quotient: Int -> Int { (members[-2,2] - 0) -> 1 }
pred preserves { all x: allowed | x.quotient = 1 }
assert GuardedRewrite { certify implies preserves }
check GuardedRewrite for 4 Int expect 0
assert UnguardedRewrite { preserves }
check UnguardedRewrite for 4 Int expect 1
