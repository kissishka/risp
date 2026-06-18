# Equivalent to macros.lisp: a plain `while` loop (Python's native control flow,
# what the risp `while` macro expands to).
i = 0
total = 0
while i < 1000000:
    total += i
    i += 1
print(total)
