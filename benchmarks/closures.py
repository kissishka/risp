# Equivalent to closures.lisp: a counter closure capturing a private cell,
# ticked a million times. (A `for` loop drives it, since Python can't recurse a
# million deep — risp's tail calls can.)
def make_counter():
    n = 0

    def tick():
        nonlocal n
        n += 1
        return n

    return tick


c = make_counter()
r = 0
for _ in range(1000000):
    r = c()
print(r)
