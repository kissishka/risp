from functools import reduce
import operator

xs = range(1, 200001)
print(reduce(operator.add, map(lambda x: x * x, xs), 0))
