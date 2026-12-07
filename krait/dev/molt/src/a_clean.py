# 一个干净的小模块：类型都能从字面量与调用点推出来
def add(a, b):
    return a + b

def scale(x, k):
    return x * k

def main():
    int total = 0
    total = add(2, 3)
    y = scale(total, 4)
    if y > 10:
        print("big")
    elif y > 5:
        print("mid")
    else:
        print("small")
    for i in range(0, 3):
        print(i)
    while total > 0:
        total -= 1

main()
