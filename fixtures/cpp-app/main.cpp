#include <iostream>
int add(int a, int b) { return a + b; }
int main() {
    if (add(2, 3) != 5) { std::cerr << "bad add\n"; return 1; }
    std::cout << "ok\n";
    return 0;
}
