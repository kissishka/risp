# CPython's lazy/fused counterpart to fused_mapfold.lisp: reduce over a map of a
# range, all LAZY (range and map are iterators), so no intermediate list is built
# — the same allocation profile the risp `sum-of` fusion targets. This is the
# idiom CPython wins the eager mapfold with; here it races the fused risp loop.
from functools import reduce
import operator

print(reduce(operator.add, map(lambda x: x * x, range(1, 200001)), 0))
