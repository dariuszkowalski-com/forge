#include <vector>

template <typename T>
class Stack {
public:
    void push(const T& value) { items.push_back(value); }

private:
    std::vector<T> items;
};
