def sum_to(n):
    acc = 0
    while n != 0:
        acc += n
        n -= 1
    return acc


print(sum_to(1000000))
