import unittest
from restoration import qualify
class RestorationTests(unittest.TestCase):
    def ax(self,path='/a',text='original',checked=True):
        return {'application_registered':True,'errors':[],'pid':2,'rows':[{'path':path,'role':'text','label':path+'/initial.txt','text':text,'checked':checked,'states':['enabled'],'parents':[{'path':path,'role':'frame','label':path+'/initial.txt'}]}]}
    def test_only_runtime_paths_and_declared_input_root_are_normalized(self):
        r=qualify(self.ax('/a'),self.ax('/b'),before_input='/a',after_input='/b');self.assertTrue(r['public_state_equal'])
        r=qualify(self.ax('/a'),self.ax('/b',text='changed'),before_input='/a',after_input='/b');self.assertFalse(r['public_state_equal'])
        r=qualify(self.ax('/a'),self.ax('/b',checked=False),before_input='/a',after_input='/b');self.assertFalse(r['public_state_equal'])
    def test_unknown_acquisition_cannot_pass(self):
        a=self.ax();a['errors']=['failed']
        with self.assertRaises(ValueError):qualify(a,self.ax(),before_input='/a',after_input='/a')
