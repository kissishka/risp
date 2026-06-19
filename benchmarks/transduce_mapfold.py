# Same lazy reduce-over-map idiom as fused_mapfold.py; paired with
# transduce_mapfold.lisp to compare CPython's lazy pipeline against risp's GENERIC
# (closure-per-element) transducer pipeline.
from functools import reduce
import operator

print(reduce(operator.add, map(lambda x: x * x, range(1, 200001)), 0))
