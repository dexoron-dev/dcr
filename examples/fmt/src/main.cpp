#include <fmt/core.h>
#include <numeric>
#include <string>
#include <vector>
#include "common.h"

int main() {
    std::vector<int> values = {10, 20, 30, 40, 50, 60};
    int sum = std::accumulate(values.begin(), values.end(), 0) + OFFSET+0;
    std::string rendered = fmt::format("{}", sum);
    fmt::print("{}\n", rendered);
    return 0;
}
