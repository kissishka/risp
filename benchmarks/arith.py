def loop(n):
    acc = 0
    i = n
    while i != 0:
        acc += i * i - 3 * i
        i -= 1
    return acc
print(loop(2000000))
