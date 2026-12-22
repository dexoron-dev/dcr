bench: a0.o a1.o a2.o a3.o a4.o a5.o a6.o a7.o a8.o a9.o a10.o a11.o a12.o libcore.a
	gcc $^  -o $@
a0.o: src/main.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a1.o: src/u0.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a2.o: src/u1.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a3.o: src/u2.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a4.o: src/u3.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a5.o: src/u4.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a6.o: src/u5.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a7.o: src/u6.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a8.o: src/u7.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a9.o: src/u8.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a10.o: src/u9.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a11.o: src/u10.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
a12.o: src/u11.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
b0.o: lib/src/b0.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
b1.o: lib/src/b1.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
b2.o: lib/src/b2.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
b3.o: lib/src/b3.c
	gcc -O2 -DNDEBUG -Ilib/src -MMD -MF $@.d -c $< -o $@
libcore.a: b0.o b1.o b2.o b3.o
	ar rcs $@ $^
-include $(wildcard *.d)
