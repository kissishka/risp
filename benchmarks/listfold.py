from functools import reduce
import operator

xs = list(range(1, 200001))
print(reduce(operator.add, xs, 0))
