#include <stdio.h>
#include "common.h"
int u0(int);
int u1(int);
int u2(int);
int u3(int);
int u4(int);
int u5(int);
int u6(int);
int u7(int);
int u8(int);
int u9(int);
int u10(int);
int u11(int);
#include <zlib.h>
int main(void){int v=OFFSET+0+u0(10)+u1(10)+u2(10)+u3(10)+u4(10)+u5(10)+u6(10)+u7(10)+u8(10)+u9(10)+u10(10)+u11(10)+(int)compressBound(10);printf("%d\n",v);return 0;}
