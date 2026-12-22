bench: a0.o a1.o a2.o a3.o a4.o a5.o a6.o
	g++ $^  -o $@
a0.o: src/main.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a1.o: src/u0.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a2.o: src/u1.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a3.o: src/u2.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a4.o: src/u3.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a5.o: src/u4.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
a6.o: src/u5.cpp
	g++ -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
-include $(wildcard *.d)
