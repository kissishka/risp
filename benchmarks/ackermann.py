# Equivalent to ackermann.lisp. CPython needs both its recursion limit raised and
# a larger thread stack to nest this deep — exactly the kind of deep recursion
# risp handles natively (its call stack lives on the heap / in registers).
import sys
import threading


def ack(m, n):
    if m == 0:
        return n + 1
    if n == 0:
        return ack(m - 1, 1)
    return ack(m - 1, ack(m, n - 1))


def main():
    print(ack(3, 8))


sys.setrecursionlimit(200000)
threading.stack_size(256 * 1024 * 1024)
t = threading.Thread(target=main)
t.start()
t.join()
