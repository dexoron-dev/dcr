#include <array>
#include <numeric>
#include "common.h"
int u3(int x) {std::array<int,4> a{x,x,x,x}; return std::accumulate(a.begin(),a.end(),0)/4 + OFFSET + 3; }
