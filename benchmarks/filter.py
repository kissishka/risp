from functools import reduce
import operator

xs = range(1, 200001)
print(reduce(operator.add, filter(lambda x: x > 100000, xs), 0))
