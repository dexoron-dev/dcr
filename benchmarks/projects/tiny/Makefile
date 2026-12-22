bench: a0.o
	gcc $^  -o $@
a0.o: src/main.c
	gcc -O2 -DNDEBUG  -MMD -MF $@.d -c $< -o $@
-include $(wildcard *.d)
