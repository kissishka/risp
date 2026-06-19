# CPython's lazy/fused counterpart to fused_filter.lisp: reduce over a lazily
# filtered range — no intermediate list materialised — racing the fused risp loop.
from functools import reduce
import operator

print(reduce(operator.add, filter(lambda x: x > 100000, range(1, 200001)), 0))
