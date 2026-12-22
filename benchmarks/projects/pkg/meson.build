project('bench','c',default_options:['buildtype=plain','warning_level=0','b_staticpic=false'])
executable('bench',['src/main.c', 'src/u0.c', 'src/u1.c', 'src/u2.c', 'src/u3.c', 'src/u4.c', 'src/u5.c', 'src/u6.c', 'src/u7.c', 'src/u8.c', 'src/u9.c', 'src/u10.c', 'src/u11.c'],c_args:['-O2', '-DNDEBUG'],dependencies:dependency('zlib',method:'pkg-config'))
