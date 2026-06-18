# Equivalent to dispatch.lisp: the same 2M-iteration loop expressed with Python's
# native control flow — `if/elif/else` (≈ cond), `and`/`or`, and local binding
# (≈ let). A `while` loop stands in for risp's tail recursion.
i = 2000000
k = 0
acc = 0
while i != 0:
    nk = 0 if k >= 4 else k + 1
    j = i - 1
    if k == 0 and i > 0:
        acc = acc + 1
    elif k == 1 or k == 2:
        acc = acc + 2
    elif k == 3:
        t = k * k
        acc = acc + t
    else:
        acc = acc + 5
    i = j
    k = nk
print(acc)
